//! Transaction manager for Modbus/TCP pipelining.
//!
//! Manages up to 16 concurrent in-flight transactions, matched by Transaction ID.
//! Uses a fixed-size ring indexed by `transaction_id % MAX_SLOTS` to avoid `HashMap` overhead.

use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};

use bytes::Bytes;
use parking_lot::Mutex;
use rusty_modbus_codec::DecodeError;
use rusty_modbus_frame::OwnedResponsePdu;
use rusty_modbus_tcp::TransportError;
use rusty_modbus_types::{FunctionCode, TransactionId, UnitId};
use tokio::sync::{Notify, oneshot};
use tokio::time::Instant;

use crate::error::ClientError;
use crate::session::{SessionRetirementReason, SessionReuseSafety};

/// Maximum number of concurrent in-flight transactions.
pub(crate) const MAX_SLOTS: usize = 16;

#[derive(Clone, Copy)]
struct ExpectedResponse {
    unit_id: UnitId,
    function_code: FunctionCode,
}

/// Result of dispatching one transport response frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompletionOutcome {
    /// The frame completed the matching request with a decoded response.
    Delivered,
    /// The matching request was already due and completed with a timeout.
    Expired,
    /// No active transaction matched the frame.
    UnknownOrDuplicate,
    /// The frame's Unit Identifier did not match the pending request.
    UnitMismatch {
        /// Unit Identifier carried by the request.
        expected: u8,
        /// Unit Identifier carried by the response.
        got: u8,
    },
    /// The decoded response had the wrong normal or exception function code.
    FunctionRejected {
        /// Function code carried by the request.
        expected: u8,
        /// Function code carried by the response.
        got: u8,
    },
    /// The envelope matched, but its PDU could not be decoded.
    CodecRejected(DecodeError),
}

/// A pending transaction waiting for a response.
pub(crate) struct PendingTransaction {
    /// The transaction ID this slot was registered for.
    pub txn_id: TransactionId,
    /// Channel to send the response (or error) to the caller.
    pub sender: oneshot::Sender<Result<OwnedResponsePdu, ClientError>>,
    /// When the request was registered for sending.
    pub sent_at: Instant,
    /// Absolute deadline for this request attempt.
    pub deadline: Instant,
    expected: ExpectedResponse,
}

/// Fixed-size transaction manager for pipelining.
pub(crate) struct TransactionManager {
    next_id: AtomicU16,
    slots: [Mutex<Option<PendingTransaction>>; MAX_SLOTS],
    deadline_changed: Notify,
    reuse_safety: Arc<SessionReuseSafety>,
    #[cfg(test)]
    scheduler_scans: std::sync::atomic::AtomicUsize,
}

impl TransactionManager {
    /// Create a new transaction manager.
    pub fn new() -> Self {
        Self {
            next_id: AtomicU16::new(1), // Keep 0 reserved; some devices treat it specially.
            slots: std::array::from_fn(|_| Mutex::new(None)),
            deadline_changed: Notify::new(),
            reuse_safety: Arc::new(SessionReuseSafety::new()),
            #[cfg(test)]
            scheduler_scans: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Clone the one client-wide reuse-safety authority.
    pub(crate) fn reuse_safety(&self) -> Arc<SessionReuseSafety> {
        Arc::clone(&self.reuse_safety)
    }

    fn next_transaction_id(&self) -> TransactionId {
        loop {
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            if id != 0 {
                return TransactionId(id);
            }
        }
    }

    /// Allocate a new transaction ID and register a pending transaction.
    ///
    /// Tries sequential IDs until a free slot is found, avoiding
    /// `TransactionConflict` when slow responses occupy a slot whose
    /// modular index would collide with the next sequential ID.
    ///
    /// Returns the transaction ID and a receiver that will yield the response.
    ///
    /// # Errors
    ///
    /// Returns `ClientError::TransactionConflict` if all slots are occupied.
    pub fn register(
        &self,
        unit_id: UnitId,
        function_code: FunctionCode,
        deadline: Instant,
    ) -> Result<
        (
            TransactionId,
            oneshot::Receiver<Result<OwnedResponsePdu, ClientError>>,
        ),
        ClientError,
    > {
        let mut seen_slots = [false; MAX_SLOTS];
        let mut seen_count = 0;

        while seen_count < MAX_SLOTS {
            let txn_id = self.next_transaction_id();
            let slot_idx = txn_id.0 as usize % MAX_SLOTS;
            if !seen_slots[slot_idx] {
                seen_slots[slot_idx] = true;
                seen_count += 1;
            }

            let mut slot = self.slots[slot_idx].lock();
            if slot.is_none() {
                let (tx, rx) = oneshot::channel();

                *slot = Some(PendingTransaction {
                    txn_id,
                    sender: tx,
                    sent_at: Instant::now(),
                    deadline,
                    expected: ExpectedResponse {
                        unit_id,
                        function_code,
                    },
                });

                self.deadline_changed.notify_one();
                return Ok((txn_id, rx));
            }
        }

        let last_id = self.next_id.load(Ordering::Relaxed).wrapping_sub(1);
        Err(ClientError::TransactionConflict(TransactionId(last_id)))
    }

    /// Register a transaction with an exact-slot RAII cleanup guard.
    pub fn register_guarded(
        &self,
        unit_id: UnitId,
        function_code: FunctionCode,
        deadline: Instant,
    ) -> Result<
        (
            TransactionRegistration<'_>,
            oneshot::Receiver<Result<OwnedResponsePdu, ClientError>>,
        ),
        ClientError,
    > {
        let (txn_id, receiver) = self.register(unit_id, function_code, deadline)?;
        Ok((
            TransactionRegistration {
                manager: self,
                txn_id,
            },
            receiver,
        ))
    }

    /// Correlate a Modbus/TCP response with an exact pending transaction.
    ///
    /// Verifies that the stored transaction ID matches the response's ID
    /// to prevent stale responses from being delivered to the wrong caller.
    ///
    /// An unknown, duplicate, or same-ring response leaves every active slot
    /// unchanged. Once the transaction ID matches, deadline expiry takes
    /// precedence; otherwise Unit Identifier, decoding, and function identity
    /// errors are terminal for that request.
    pub fn complete_response(
        &self,
        txn_id: TransactionId,
        response_unit_id: UnitId,
        pdu: Bytes,
    ) -> CompletionOutcome {
        let slot_idx = txn_id.0 as usize % MAX_SLOTS;
        let mut slot = self.slots[slot_idx].lock();

        if slot.as_ref().is_none_or(|pending| pending.txn_id != txn_id) {
            self.reuse_safety
                .retire(SessionRetirementReason::UnknownOrDuplicateResponse);
            return CompletionOutcome::UnknownOrDuplicate;
        }

        let pending = slot.take().expect("transaction ID matched above");
        let expired = pending.deadline <= Instant::now();
        drop(slot);
        self.deadline_changed.notify_one();
        if expired {
            self.reuse_safety
                .retire(SessionRetirementReason::ResponseExpired);
            let _ = pending.sender.send(Err(ClientError::Timeout));
            return CompletionOutcome::Expired;
        }
        deliver_response(&self.reuse_safety, pending, response_unit_id, pdu)
    }

    /// Correlate an RTU response with the oldest outstanding transaction.
    ///
    /// RTU responses carry no transaction ID, so they cannot be matched by ID.
    /// Under the RTU half-duplex single-in-flight invariant (enforced by
    /// [`ModbusClient::from_rtu_transport`](crate::ModbusClient::from_rtu_transport))
    /// there is at most one outstanding transaction; if more than one is somehow
    /// present, the oldest (earliest `sent_at`) is selected to preserve FIFO
    /// ordering. Before the deadline, a response for another Unit Identifier is
    /// unrelated multidrop traffic and leaves that transaction pending. A due
    /// transaction expires before Unit Identifier matching.
    ///
    /// RTU has no transaction identifier, so a late response with the same
    /// Unit Identifier and function envelope is indistinguishable from the
    /// active request.
    pub fn complete_oldest_response(
        &self,
        response_unit_id: UnitId,
        pdu: Bytes,
    ) -> CompletionOutcome {
        let Some(idx) = self.oldest_slot() else {
            self.reuse_safety
                .retire(SessionRetirementReason::UnknownOrDuplicateResponse);
            return CompletionOutcome::UnknownOrDuplicate;
        };

        let mut slot = self.slots[idx].lock();
        let Some(pending) = slot.as_ref() else {
            self.reuse_safety
                .retire(SessionRetirementReason::UnknownOrDuplicateResponse);
            return CompletionOutcome::UnknownOrDuplicate;
        };
        if pending.deadline <= Instant::now() {
            let pending = slot.take().expect("pending transaction checked above");
            drop(slot);
            self.deadline_changed.notify_one();
            self.reuse_safety
                .retire(SessionRetirementReason::ResponseExpired);
            let _ = pending.sender.send(Err(ClientError::Timeout));
            return CompletionOutcome::Expired;
        }
        let expected = pending.expected.unit_id.0;
        let got = response_unit_id.0;
        if expected != got {
            self.reuse_safety
                .retire(SessionRetirementReason::UnexpectedResponseUnit);
            return CompletionOutcome::UnitMismatch { expected, got };
        }

        let pending = slot.take().expect("pending transaction checked above");
        drop(slot);
        self.deadline_changed.notify_one();
        deliver_response(&self.reuse_safety, pending, response_unit_id, pdu)
    }

    /// Fail the oldest outstanding transaction, whose answer was a bad frame.
    ///
    /// The transport has dropped the frame and goes on, so nothing else fails.
    pub fn fail_oldest(&self, error: TransportError) {
        self.reuse_safety
            .retire(SessionRetirementReason::MalformedResponse);
        let pending = self
            .oldest_slot()
            .and_then(|idx| self.slots[idx].lock().take());
        if let Some(pending) = pending {
            self.deadline_changed.notify_one();
            let _ = pending.sender.send(Err(ClientError::Transport(error)));
        }
    }

    fn oldest_slot(&self) -> Option<usize> {
        let mut oldest: Option<(usize, Instant)> = None;
        for (idx, slot) in self.slots.iter().enumerate() {
            if let Some(p) = slot.lock().as_ref()
                && oldest.is_none_or(|(_, t)| p.sent_at < t)
            {
                oldest = Some((idx, p.sent_at));
            }
        }
        oldest.map(|(idx, _)| idx)
    }

    /// Remove one exact pending transaction after a local send failure.
    ///
    /// The caller retains and returns the transport error directly; closing the
    /// response channel here avoids constructing a response-correlation error.
    pub fn remove(&self, txn_id: TransactionId) -> bool {
        let slot_idx = txn_id.0 as usize % MAX_SLOTS;
        let mut slot = self.slots[slot_idx].lock();
        if slot.as_ref().is_none_or(|pending| pending.txn_id != txn_id) {
            return false;
        }

        slot.take().expect("transaction ID matched above");
        drop(slot);
        self.deadline_changed.notify_one();
        true
    }

    /// Cancel all pending transactions with the given error.
    pub fn cancel_all(&self, make_error: impl Fn() -> ClientError) {
        let mut cancelled = false;
        for slot in &self.slots {
            let mut slot = slot.lock();
            if let Some(pending) = slot.take() {
                let _ = pending.sender.send(Err(make_error()));
                cancelled = true;
            }
        }
        if cancelled {
            self.deadline_changed.notify_one();
        }
    }

    /// Expire due transactions and return the nearest remaining deadline.
    fn expire_due_and_next_deadline(&self, now: Instant) -> Option<Instant> {
        #[cfg(test)]
        self.scheduler_scans
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        let mut expired = false;
        let mut nearest = None;
        for slot in &self.slots {
            let mut slot = slot.lock();
            if slot.as_ref().is_some_and(|pending| pending.deadline <= now) {
                let pending = slot.take().expect("due transaction checked above");
                self.reuse_safety
                    .retire(SessionRetirementReason::RequestTimedOut);
                let _ = pending.sender.send(Err(ClientError::Timeout));
                expired = true;
            } else if let Some(deadline) = slot.as_ref().map(|pending| pending.deadline)
                && nearest.is_none_or(|current| deadline < current)
            {
                nearest = Some(deadline);
            }
        }
        if expired {
            self.deadline_changed.notify_one();
        }
        nearest
    }

    /// Run the exact-deadline scheduler until its task is cancelled.
    pub async fn run_deadline_scheduler(&self) {
        loop {
            let notified = self.deadline_changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            match self.expire_due_and_next_deadline(Instant::now()) {
                Some(deadline) => {
                    tokio::select! {
                        biased;
                        () = notified.as_mut() => {}
                        () = tokio::time::sleep_until(deadline) => {}
                    }
                }
                None => notified.as_mut().await,
            }
        }
    }

    /// Number of currently pending transactions.
    #[must_use]
    pub fn pending_count(&self) -> usize {
        self.slots.iter().filter(|s| s.lock().is_some()).count()
    }

    #[cfg(test)]
    fn scheduler_scan_count(&self) -> usize {
        self.scheduler_scans
            .load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Removes one exact transaction slot when its request future is dropped.
pub(crate) struct TransactionRegistration<'a> {
    manager: &'a TransactionManager,
    txn_id: TransactionId,
}

impl TransactionRegistration<'_> {
    /// The transaction ID owned by this registration.
    pub(crate) fn transaction_id(&self) -> TransactionId {
        self.txn_id
    }
}

impl Drop for TransactionRegistration<'_> {
    fn drop(&mut self) {
        self.manager.remove(self.txn_id);
    }
}

fn deliver_response(
    reuse_safety: &SessionReuseSafety,
    pending: PendingTransaction,
    response_unit_id: UnitId,
    pdu: Bytes,
) -> CompletionOutcome {
    let expected_unit_id = pending.expected.unit_id.0;
    let got_unit_id = response_unit_id.0;
    if expected_unit_id != got_unit_id {
        reuse_safety.retire(SessionRetirementReason::UnexpectedResponseUnit);
        let _ = pending
            .sender
            .send(Err(ClientError::UnexpectedResponseUnitId {
                expected: expected_unit_id,
                got: got_unit_id,
            }));
        return CompletionOutcome::UnitMismatch {
            expected: expected_unit_id,
            got: got_unit_id,
        };
    }

    let response = match OwnedResponsePdu::from_pdu(pdu) {
        Ok(response) => response,
        Err(error) => {
            reuse_safety.retire(SessionRetirementReason::MalformedResponse);
            let _ = pending.sender.send(Err(ClientError::Codec(error)));
            return CompletionOutcome::CodecRejected(error);
        }
    };

    let expected = pending.expected.function_code.code();
    let got = response.function_code();
    if got != expected && got != (expected | 0x80) {
        reuse_safety.retire(SessionRetirementReason::UnexpectedResponseFunction);
        let _ = pending
            .sender
            .send(Err(ClientError::UnexpectedResponse { expected, got }));
        return CompletionOutcome::FunctionRejected { expected, got };
    }

    let _ = pending.sender.send(Ok(response));
    CompletionOutcome::Delivered
}

#[cfg(test)]
mod tests {
    use rusty_modbus_frame::FrameError;

    use super::*;

    type ResponseReceiver = oneshot::Receiver<Result<OwnedResponsePdu, ClientError>>;

    fn register_pending(
        manager: &TransactionManager,
        unit_id: u8,
        function_code: FunctionCode,
    ) -> (TransactionId, ResponseReceiver) {
        manager
            .register(
                UnitId(unit_id),
                function_code,
                Instant::now() + std::time::Duration::from_secs(5),
            )
            .expect("transaction slot should be available")
    }

    fn register(manager: &TransactionManager) -> TransactionId {
        let (txn_id, _rx) = register_pending(manager, 1, FunctionCode::ReadHoldingRegisters);
        txn_id
    }

    fn receive(rx: ResponseReceiver) -> Result<OwnedResponsePdu, ClientError> {
        rx.blocking_recv()
            .expect("transaction sender should deliver a terminal result")
    }

    fn holding_register_response(value: u16) -> Bytes {
        let [high, low] = value.to_be_bytes();
        Bytes::from(vec![0x03, 0x02, high, low])
    }

    fn guarded(manager: &TransactionManager) -> (TransactionRegistration<'_>, ResponseReceiver) {
        manager
            .register_guarded(
                UnitId(1),
                FunctionCode::ReadHoldingRegisters,
                Instant::now() + std::time::Duration::from_hours(1),
            )
            .unwrap()
    }

    fn assert_waiting(receiver: &mut ResponseReceiver) {
        assert!(matches!(
            receiver.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
    }

    fn assert_register_value(receiver: &mut ResponseReceiver, expected: u16) {
        // Nonblocking: mutations must fail an assertion, never wait for a lost sender.
        let response = receiver.try_recv().unwrap().unwrap();
        let OwnedResponsePdu::ReadHoldingRegisters(registers) = response else {
            panic!("expected a holding-register response");
        };
        assert_eq!(registers.count(), 1);
        assert_eq!(registers.register(0), expected);
    }

    #[test]
    fn reclaim_guard_drop_keeps_unrelated_slot_and_rejects_late_reply() {
        let manager = TransactionManager::new();
        let (cancelled, mut cancelled_rx) = guarded(&manager);
        let cancelled_id = cancelled.transaction_id();
        let (live, mut live_rx) = guarded(&manager);
        assert_eq!(manager.pending_count(), 2);

        drop(cancelled);
        assert_eq!(manager.pending_count(), 1);
        assert!(matches!(
            cancelled_rx.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
        assert_waiting(&mut live_rx);
        assert_eq!(
            manager.complete_response(cancelled_id, UnitId(1), holding_register_response(0xDEAD)),
            CompletionOutcome::UnknownOrDuplicate
        );
        assert_eq!(manager.pending_count(), 1);
        assert_waiting(&mut live_rx);
        assert_eq!(
            manager.complete_response(
                live.transaction_id(),
                UnitId(1),
                holding_register_response(0x1234)
            ),
            CompletionOutcome::Delivered
        );
        assert_register_value(&mut live_rx, 0x1234);
        drop(live);
        assert_eq!(manager.pending_count(), 0);
    }

    #[test]
    fn reclaim_after_wrap_reused_index_rejects_old_full_id() {
        let manager = TransactionManager::new();
        manager.next_id.store(u16::MAX, Ordering::Relaxed);
        let (old, mut old_rx) = guarded(&manager);
        let old_id = old.transaction_id();
        let (unrelated, mut unrelated_rx) = guarded(&manager);
        assert_eq!(old_id, TransactionId(u16::MAX));
        assert_eq!(unrelated.transaction_id(), TransactionId(1));
        drop(old);
        assert!(matches!(
            old_rx.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));

        // Seed the later post-wrap collision instead of making 65k network calls.
        // These are DIFFERENT full IDs; same-ID reuse after a full cycle is not proved.
        manager.next_id.store(15, Ordering::Relaxed);
        let (fresh, mut fresh_rx) = guarded(&manager);
        let fresh_id = fresh.transaction_id();
        assert_ne!(fresh_id, old_id);
        assert_eq!(
            usize::from(old_id.0) % MAX_SLOTS,
            usize::from(fresh_id.0) % MAX_SLOTS
        );
        assert_eq!(manager.pending_count(), 2);
        assert_eq!(
            manager.complete_response(old_id, UnitId(1), holding_register_response(0xDEAD)),
            CompletionOutcome::UnknownOrDuplicate
        );
        assert_eq!(manager.pending_count(), 2);
        assert_waiting(&mut fresh_rx);
        assert_waiting(&mut unrelated_rx);
        assert_eq!(
            manager.complete_response(fresh_id, UnitId(1), holding_register_response(0xBEEF)),
            CompletionOutcome::Delivered
        );
        assert_register_value(&mut fresh_rx, 0xBEEF);
        assert_waiting(&mut unrelated_rx);
        assert_eq!(
            manager.complete_response(
                unrelated.transaction_id(),
                UnitId(1),
                holding_register_response(0x1234)
            ),
            CompletionOutcome::Delivered
        );
        assert_register_value(&mut unrelated_rx, 0x1234);
        drop((fresh, unrelated));
        assert_eq!(manager.pending_count(), 0);
    }

    #[test]
    fn reclaim_one_guard_restores_full_wrapped_ring_without_mutating_live_receivers() {
        let manager = TransactionManager::new();
        manager.next_id.store(u16::MAX - 1, Ordering::Relaxed);
        let mut pending: Vec<_> = (0..MAX_SLOTS).map(|_| guarded(&manager)).collect();
        let mut ids: Vec<_> = pending
            .iter()
            .map(|(guard, _)| guard.transaction_id().0)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), MAX_SLOTS);
        assert!(!ids.contains(&0));
        assert_eq!(manager.pending_count(), MAX_SLOTS);
        assert!(matches!(
            manager.register_guarded(
                UnitId(1),
                FunctionCode::ReadHoldingRegisters,
                Instant::now()
            ),
            Err(ClientError::TransactionConflict(_))
        ));
        assert_eq!(manager.pending_count(), MAX_SLOTS);
        for (_, receiver) in &mut pending {
            assert_waiting(receiver);
        }

        let (cancelled, mut cancelled_rx) = pending.remove(4);
        let cancelled_id = cancelled.transaction_id();
        drop(cancelled);
        assert_eq!(manager.pending_count(), MAX_SLOTS - 1);
        assert!(matches!(
            cancelled_rx.try_recv(),
            Err(oneshot::error::TryRecvError::Closed)
        ));
        let (fresh, mut fresh_rx) = guarded(&manager);
        let fresh_id = fresh.transaction_id();
        assert_ne!(fresh_id, cancelled_id);
        assert_ne!(fresh_id.0, 0);
        assert!(
            pending
                .iter()
                .all(|(guard, _)| guard.transaction_id() != fresh_id)
        );
        assert_eq!(
            usize::from(fresh_id.0) % MAX_SLOTS,
            usize::from(cancelled_id.0) % MAX_SLOTS
        );
        assert_eq!(manager.pending_count(), MAX_SLOTS);
        assert!(matches!(
            manager.register_guarded(
                UnitId(1),
                FunctionCode::ReadHoldingRegisters,
                Instant::now()
            ),
            Err(ClientError::TransactionConflict(_))
        ));
        assert_eq!(
            manager.complete_response(cancelled_id, UnitId(1), holding_register_response(0xDEAD)),
            CompletionOutcome::UnknownOrDuplicate
        );
        assert_waiting(&mut fresh_rx);
        for (_, receiver) in &mut pending {
            assert_waiting(receiver);
        }
        for (index, (guard, mut receiver)) in pending.into_iter().enumerate() {
            let value = 0x1000 + u16::try_from(index).unwrap();
            assert_eq!(
                manager.complete_response(
                    guard.transaction_id(),
                    UnitId(1),
                    holding_register_response(value)
                ),
                CompletionOutcome::Delivered
            );
            assert_register_value(&mut receiver, value);
        }
        assert_eq!(manager.pending_count(), 1);
        assert_eq!(
            manager.complete_response(fresh_id, UnitId(1), holding_register_response(0xCAFE)),
            CompletionOutcome::Delivered
        );
        assert_register_value(&mut fresh_rx, 0xCAFE);
        drop(fresh);
        assert_eq!(manager.pending_count(), 0);
    }

    #[test]
    fn reclaim_expired_wrapped_slot_survives_old_guard_drop_and_late_reply() {
        let manager = TransactionManager::new();
        manager.next_id.store(u16::MAX, Ordering::Relaxed);
        let due = Instant::now();
        let (expired, mut expired_rx) = manager
            .register_guarded(UnitId(1), FunctionCode::ReadHoldingRegisters, due)
            .unwrap();
        let expired_id = expired.transaction_id();
        let (unrelated, mut unrelated_rx) = guarded(&manager);
        assert!(manager.expire_due_and_next_deadline(due).is_some());
        assert!(matches!(
            expired_rx.try_recv(),
            Ok(Err(ClientError::Timeout))
        ));
        assert_eq!(manager.pending_count(), 1);

        manager.next_id.store(15, Ordering::Relaxed);
        let (fresh, mut fresh_rx) = guarded(&manager);
        assert_eq!(
            usize::from(fresh.transaction_id().0) % MAX_SLOTS,
            usize::from(expired_id.0) % MAX_SLOTS
        );
        drop(expired); // An obsolete registration must not remove the replacement.
        assert_eq!(manager.pending_count(), 2);
        assert_eq!(
            manager.complete_response(expired_id, UnitId(1), holding_register_response(0xDEAD)),
            CompletionOutcome::UnknownOrDuplicate
        );
        assert_waiting(&mut fresh_rx);
        assert_waiting(&mut unrelated_rx);
        assert_eq!(
            manager.complete_response(
                fresh.transaction_id(),
                UnitId(1),
                holding_register_response(0xBEEF)
            ),
            CompletionOutcome::Delivered
        );
        assert_register_value(&mut fresh_rx, 0xBEEF);
        assert_eq!(
            manager.complete_response(
                unrelated.transaction_id(),
                UnitId(1),
                holding_register_response(0x1234)
            ),
            CompletionOutcome::Delivered
        );
        assert_register_value(&mut unrelated_rx, 0x1234);
        drop((fresh, unrelated));
        assert_eq!(manager.pending_count(), 0);
    }

    #[test]
    fn reclaim_cancel_all_fences_old_guards_and_replies_from_fresh_manager_slots() {
        let manager = TransactionManager::new();
        manager.next_id.store(u16::MAX - 2, Ordering::Relaxed);
        let mut old: Vec<_> = (0..4).map(|_| guarded(&manager)).collect();
        let old_ids: Vec<_> = old
            .iter()
            .map(|(guard, _)| guard.transaction_id())
            .collect();
        manager.cancel_all(|| ClientError::ShuttingDown);
        assert_eq!(manager.pending_count(), 0);
        for (_, receiver) in &mut old {
            assert!(matches!(
                receiver.try_recv(),
                Ok(Err(ClientError::ShuttingDown))
            ));
        }

        // Manager-only reuse probe: this does NOT reopen a shut-down ModbusClient.
        manager.next_id.store(13, Ordering::Relaxed);
        let mut fresh: Vec<_> = (0..4).map(|_| guarded(&manager)).collect();
        assert!(
            fresh
                .iter()
                .all(|(guard, _)| !old_ids.contains(&guard.transaction_id()))
        );
        drop(old);
        assert_eq!(manager.pending_count(), 4);
        for id in old_ids {
            assert_eq!(
                manager.complete_response(id, UnitId(1), holding_register_response(0xDEAD)),
                CompletionOutcome::UnknownOrDuplicate
            );
        }
        assert_eq!(manager.pending_count(), 4);
        for (_, receiver) in &mut fresh {
            assert_waiting(receiver);
        }
        for (index, (guard, mut receiver)) in fresh.into_iter().enumerate() {
            let value = 0x2000 + u16::try_from(index).unwrap();
            assert_eq!(
                manager.complete_response(
                    guard.transaction_id(),
                    UnitId(1),
                    holding_register_response(value)
                ),
                CompletionOutcome::Delivered
            );
            assert_register_value(&mut receiver, value);
        }
        assert_eq!(manager.pending_count(), 0);
    }

    #[test]
    fn transaction_ids_skip_zero_after_wraparound() {
        let manager = TransactionManager::new();
        manager.next_id.store(u16::MAX, Ordering::Relaxed);

        assert_eq!(register(&manager), TransactionId(u16::MAX));
        assert_eq!(register(&manager), TransactionId(1));
    }

    #[test]
    fn register_fills_ring_across_wrap_without_allocating_zero() {
        let manager = TransactionManager::new();
        manager.next_id.store(u16::MAX - 1, Ordering::Relaxed);

        let mut ids = Vec::with_capacity(MAX_SLOTS);
        for _ in 0..MAX_SLOTS {
            ids.push(register(&manager).0);
        }

        assert!(!ids.contains(&0));
        assert_eq!(manager.pending_count(), MAX_SLOTS);
        assert!(
            manager
                .register(
                    UnitId(1),
                    FunctionCode::ReadHoldingRegisters,
                    Instant::now() + std::time::Duration::from_secs(5),
                )
                .is_err()
        );
    }

    #[test]
    fn register_does_not_false_conflict_when_wrap_duplicates_occupied_slots() {
        let manager = TransactionManager::new();

        for _ in 1..MAX_SLOTS {
            register(&manager);
        }
        assert_eq!(manager.pending_count(), MAX_SLOTS - 1);

        manager.next_id.store(u16::MAX - 1, Ordering::Relaxed);

        let txn_id = register(&manager);
        assert_eq!(txn_id.0 as usize % MAX_SLOTS, 0);
        assert_ne!(txn_id, TransactionId(0));
        assert_eq!(manager.pending_count(), MAX_SLOTS);
    }

    #[test]
    fn tcp_wrong_unit_terminates_exact_transaction() {
        let manager = TransactionManager::new();
        let (txn_id, rx) = register_pending(&manager, 1, FunctionCode::ReadHoldingRegisters);

        assert_eq!(
            manager.complete_response(txn_id, UnitId(2), Bytes::new()),
            CompletionOutcome::UnitMismatch {
                expected: 1,
                got: 2,
            }
        );
        assert!(matches!(
            receive(rx),
            Err(ClientError::UnexpectedResponseUnitId {
                expected: 1,
                got: 2
            })
        ));
        assert_eq!(manager.pending_count(), 0);
    }

    #[test]
    fn tcp_wrong_normal_function_is_terminal() {
        let manager = TransactionManager::new();
        let (txn_id, rx) = register_pending(&manager, 1, FunctionCode::ReadHoldingRegisters);

        assert_eq!(
            manager.complete_response(
                txn_id,
                UnitId(1),
                Bytes::from_static(&[0x04, 0x02, 0x00, 0x2A]),
            ),
            CompletionOutcome::FunctionRejected {
                expected: 0x03,
                got: 0x04,
            }
        );
        assert!(matches!(
            receive(rx),
            Err(ClientError::UnexpectedResponse {
                expected: 0x03,
                got: 0x04
            })
        ));
    }

    #[test]
    fn tcp_wrong_exception_function_is_terminal() {
        let manager = TransactionManager::new();
        let (txn_id, rx) = register_pending(&manager, 1, FunctionCode::ReadHoldingRegisters);

        assert_eq!(
            manager.complete_response(txn_id, UnitId(1), Bytes::from_static(&[0x84, 0x01]),),
            CompletionOutcome::FunctionRejected {
                expected: 0x03,
                got: 0x84,
            }
        );
        assert!(matches!(
            receive(rx),
            Err(ClientError::UnexpectedResponse {
                expected: 0x03,
                got: 0x84
            })
        ));
    }

    #[test]
    fn tcp_matching_exception_is_delivered() {
        let manager = TransactionManager::new();
        let (txn_id, rx) = register_pending(&manager, 1, FunctionCode::ReadHoldingRegisters);

        assert_eq!(
            manager.complete_response(txn_id, UnitId(1), Bytes::from_static(&[0x83, 0x02]),),
            CompletionOutcome::Delivered
        );
        assert!(matches!(receive(rx), Ok(OwnedResponsePdu::Exception(_))));
    }

    #[test]
    fn tcp_response_at_deadline_expires_without_scheduler_scan() {
        let manager = TransactionManager::new();
        let (txn_id, rx) = manager
            .register(
                UnitId(1),
                FunctionCode::ReadHoldingRegisters,
                Instant::now(),
            )
            .unwrap();

        assert_eq!(
            manager.complete_response(txn_id, UnitId(1), holding_register_response(0x002A)),
            CompletionOutcome::Expired
        );
        assert!(matches!(receive(rx), Err(ClientError::Timeout)));
        assert_eq!(manager.pending_count(), 0);
    }

    #[test]
    fn tcp_unknown_id_does_not_mutate_active_transaction() {
        let manager = TransactionManager::new();
        let (txn_id, rx) = register_pending(&manager, 1, FunctionCode::ReadHoldingRegisters);

        assert_eq!(
            manager.complete_response(TransactionId(txn_id.0 + 1), UnitId(1), Bytes::new(),),
            CompletionOutcome::UnknownOrDuplicate
        );
        assert_eq!(manager.pending_count(), 1);

        assert_eq!(
            manager.complete_response(txn_id, UnitId(1), holding_register_response(0x002A)),
            CompletionOutcome::Delivered
        );
        assert!(matches!(
            receive(rx),
            Ok(OwnedResponsePdu::ReadHoldingRegisters(_))
        ));
    }

    #[test]
    fn tcp_duplicate_response_does_not_mutate_other_slots() {
        let manager = TransactionManager::new();
        let (txn_id, rx) = register_pending(&manager, 1, FunctionCode::ReadHoldingRegisters);
        assert_eq!(
            manager.complete_response(txn_id, UnitId(1), holding_register_response(0x002A)),
            CompletionOutcome::Delivered
        );
        assert!(receive(rx).is_ok());

        for _ in 0..32 {
            assert_eq!(
                manager.complete_response(txn_id, UnitId(1), holding_register_response(0x0011)),
                CompletionOutcome::UnknownOrDuplicate
            );
        }
        assert_eq!(manager.pending_count(), 0);
    }

    #[test]
    fn tcp_same_ring_index_with_different_full_id_is_ignored() {
        let manager = TransactionManager::new();
        let (txn_id, rx) = register_pending(&manager, 1, FunctionCode::ReadHoldingRegisters);
        let slot_count = u16::try_from(MAX_SLOTS).expect("slot count fits in a transaction ID");
        let colliding_id = TransactionId(txn_id.0 + slot_count);

        assert_eq!(
            manager.complete_response(colliding_id, UnitId(1), holding_register_response(0x0011),),
            CompletionOutcome::UnknownOrDuplicate
        );
        assert_eq!(manager.pending_count(), 1);

        assert_eq!(
            manager.complete_response(txn_id, UnitId(1), holding_register_response(0x002A)),
            CompletionOutcome::Delivered
        );
        assert!(receive(rx).is_ok());
    }

    #[test]
    fn tcp_malformed_matching_response_delivers_codec_error() {
        let manager = TransactionManager::new();
        let (txn_id, rx) = register_pending(&manager, 1, FunctionCode::ReadHoldingRegisters);

        assert!(matches!(
            manager.complete_response(txn_id, UnitId(1), Bytes::from_static(&[0x03, 0x02, 0x00]),),
            CompletionOutcome::CodecRejected(_)
        ));
        assert!(matches!(receive(rx), Err(ClientError::Codec(_))));
        assert_eq!(manager.pending_count(), 0);
    }

    #[test]
    fn rtu_wrong_unit_is_ignored_before_valid_response() {
        let manager = TransactionManager::new();
        let (_txn_id, rx) = register_pending(&manager, 1, FunctionCode::ReadHoldingRegisters);

        assert_eq!(
            manager.complete_oldest_response(UnitId(2), Bytes::new()),
            CompletionOutcome::UnitMismatch {
                expected: 1,
                got: 2,
            }
        );
        assert_eq!(manager.pending_count(), 1);

        assert_eq!(
            manager.complete_oldest_response(UnitId(1), holding_register_response(0x002A)),
            CompletionOutcome::Delivered
        );
        assert!(matches!(
            receive(rx),
            Ok(OwnedResponsePdu::ReadHoldingRegisters(_))
        ));
    }

    #[test]
    fn rtu_response_for_wrong_unit_at_deadline_expires_request() {
        let manager = TransactionManager::new();
        let (_txn_id, rx) = manager
            .register(
                UnitId(1),
                FunctionCode::ReadHoldingRegisters,
                Instant::now(),
            )
            .unwrap();

        assert_eq!(
            manager.complete_oldest_response(UnitId(2), holding_register_response(0x002A)),
            CompletionOutcome::Expired
        );
        assert!(matches!(receive(rx), Err(ClientError::Timeout)));
        assert_eq!(manager.pending_count(), 0);
    }

    #[test]
    fn rtu_response_at_deadline_expires_without_scheduler_scan() {
        let manager = TransactionManager::new();
        let (_txn_id, rx) = manager
            .register(
                UnitId(1),
                FunctionCode::ReadHoldingRegisters,
                Instant::now(),
            )
            .unwrap();

        assert_eq!(
            manager.complete_oldest_response(UnitId(1), holding_register_response(0x002A)),
            CompletionOutcome::Expired
        );
        assert!(matches!(receive(rx), Err(ClientError::Timeout)));
        assert_eq!(manager.pending_count(), 0);
    }

    #[test]
    fn rtu_wrong_function_is_terminal() {
        let manager = TransactionManager::new();
        let (_txn_id, rx) = register_pending(&manager, 1, FunctionCode::ReadHoldingRegisters);

        assert_eq!(
            manager.complete_oldest_response(
                UnitId(1),
                Bytes::from_static(&[0x04, 0x02, 0x00, 0x2A]),
            ),
            CompletionOutcome::FunctionRejected {
                expected: 0x03,
                got: 0x04,
            }
        );
        assert!(matches!(
            receive(rx),
            Err(ClientError::UnexpectedResponse {
                expected: 0x03,
                got: 0x04
            })
        ));
        assert_eq!(manager.pending_count(), 0);
    }

    #[test]
    fn rtu_response_without_active_request_is_ignored() {
        let manager = TransactionManager::new();

        assert_eq!(
            manager.complete_oldest_response(UnitId(1), holding_register_response(0x002A)),
            CompletionOutcome::UnknownOrDuplicate
        );
        assert_eq!(manager.pending_count(), 0);
    }

    #[test]
    fn a_dropped_frame_fails_only_the_oldest_request() {
        let bad_frame = || {
            TransportError::FrameDropped(FrameError::CrcMismatch {
                expected: 1,
                actual: 2,
            })
        };
        let manager = TransactionManager::new();
        let (_, mut first) = register_pending(&manager, 1, FunctionCode::ReadHoldingRegisters);
        // The clock may not have moved between the two.
        std::thread::sleep(std::time::Duration::from_millis(1));
        let (_, mut second) = register_pending(&manager, 1, FunctionCode::ReadHoldingRegisters);

        manager.fail_oldest(bad_frame());
        assert!(matches!(
            first.try_recv().unwrap(),
            Err(ClientError::Transport(TransportError::FrameDropped(_)))
        ));
        assert!(second.try_recv().is_err());
        assert_eq!(manager.pending_count(), 1);

        manager.fail_oldest(bad_frame());
        assert!(matches!(second.try_recv(), Ok(Err(_))));
        manager.fail_oldest(bad_frame());
        assert_eq!(manager.pending_count(), 0);
    }

    #[test]
    fn direct_removal_requires_exact_full_transaction_id() {
        let manager = TransactionManager::new();
        let (txn_id, rx) = register_pending(&manager, 1, FunctionCode::ReadHoldingRegisters);
        let slot_count = u16::try_from(MAX_SLOTS).expect("slot count fits in a transaction ID");
        let colliding_id = TransactionId(txn_id.0 + slot_count);

        assert!(!manager.remove(colliding_id));
        assert_eq!(manager.pending_count(), 1);
        assert!(manager.remove(txn_id));
        assert!(rx.blocking_recv().is_err());
        assert_eq!(manager.pending_count(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn nearest_deadline_expires_first_and_earlier_registration_wakes_scheduler() {
        let manager = std::sync::Arc::new(TransactionManager::new());
        let scheduler_manager = std::sync::Arc::clone(&manager);
        let scheduler = tokio::spawn(async move {
            scheduler_manager.run_deadline_scheduler().await;
        });
        tokio::task::yield_now().await;

        let start = Instant::now();
        let (_later_id, mut later_rx) = manager
            .register(
                UnitId(1),
                FunctionCode::ReadHoldingRegisters,
                start + std::time::Duration::from_millis(100),
            )
            .unwrap();
        tokio::task::yield_now().await;
        let (_earlier_id, earlier_rx) = manager
            .register(
                UnitId(1),
                FunctionCode::ReadHoldingRegisters,
                start + std::time::Duration::from_millis(20),
            )
            .unwrap();

        tokio::time::advance(std::time::Duration::from_millis(20)).await;
        assert!(matches!(
            earlier_rx.await.unwrap(),
            Err(ClientError::Timeout)
        ));
        assert!(matches!(
            later_rx.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert_eq!(manager.pending_count(), 1);

        tokio::time::advance(std::time::Duration::from_millis(80)).await;
        assert!(matches!(later_rx.await.unwrap(), Err(ClientError::Timeout)));
        assert_eq!(manager.pending_count(), 0);
        scheduler.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn idle_deadline_scheduler_has_no_periodic_scan() {
        let manager = std::sync::Arc::new(TransactionManager::new());
        let scheduler_manager = std::sync::Arc::clone(&manager);
        let scheduler = tokio::spawn(async move {
            scheduler_manager.run_deadline_scheduler().await;
        });
        tokio::task::yield_now().await;
        let scans_before = manager.scheduler_scan_count();

        tokio::time::advance(std::time::Duration::from_mins(1)).await;
        tokio::task::yield_now().await;
        assert_eq!(manager.scheduler_scan_count(), scans_before);
        scheduler.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn response_and_expiry_race_returns_timeout_for_due_deadline() {
        let manager = std::sync::Arc::new(TransactionManager::new());
        let (txn_id, rx) = manager
            .register(
                UnitId(1),
                FunctionCode::ReadHoldingRegisters,
                Instant::now(),
            )
            .unwrap();
        let completing = std::sync::Arc::clone(&manager);
        let expiring = std::sync::Arc::clone(&manager);

        let complete = tokio::spawn(async move {
            completing.complete_response(txn_id, UnitId(1), holding_register_response(0x002A))
        });
        let expire = tokio::spawn(async move {
            expiring.expire_due_and_next_deadline(Instant::now());
        });
        let (completion, expiration) = tokio::join!(complete, expire);
        let completion = completion.unwrap();
        expiration.unwrap();
        let result = rx.await.unwrap();

        assert!(matches!(result, Err(ClientError::Timeout)));
        assert!(matches!(
            completion,
            CompletionOutcome::Expired | CompletionOutcome::UnknownOrDuplicate
        ));
        assert_eq!(manager.pending_count(), 0);
    }

    #[tokio::test]
    async fn response_and_shutdown_cancellation_have_one_exact_slot_winner() {
        for _ in 0..64 {
            let manager = std::sync::Arc::new(TransactionManager::new());
            let (txn_id, rx) = manager
                .register(
                    UnitId(1),
                    FunctionCode::ReadHoldingRegisters,
                    Instant::now() + std::time::Duration::from_secs(1),
                )
                .unwrap();
            let completing = std::sync::Arc::clone(&manager);
            let cancelling = std::sync::Arc::clone(&manager);

            let complete = tokio::spawn(async move {
                completing.complete_response(txn_id, UnitId(1), holding_register_response(0x002A))
            });
            let cancel = tokio::spawn(async move {
                cancelling.cancel_all(|| ClientError::ShuttingDown);
            });
            let (completion, cancellation) = tokio::join!(complete, cancel);
            let completion = completion.unwrap();
            cancellation.unwrap();
            let result = rx.await.unwrap();

            assert!(matches!(
                result,
                Ok(OwnedResponsePdu::ReadHoldingRegisters(_)) | Err(ClientError::ShuttingDown)
            ));
            assert!(matches!(
                completion,
                CompletionOutcome::Delivered | CompletionOutcome::UnknownOrDuplicate
            ));
            assert_eq!(manager.pending_count(), 0);
            assert_eq!(
                manager.complete_response(txn_id, UnitId(1), holding_register_response(0x0011),),
                CompletionOutcome::UnknownOrDuplicate
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn late_response_after_exact_expiry_is_ignored() {
        let manager = TransactionManager::new();
        let (txn_id, rx) = manager
            .register(
                UnitId(1),
                FunctionCode::ReadHoldingRegisters,
                Instant::now(),
            )
            .unwrap();

        assert_eq!(manager.expire_due_and_next_deadline(Instant::now()), None);
        assert!(matches!(rx.await.unwrap(), Err(ClientError::Timeout)));
        assert_eq!(
            manager.complete_response(txn_id, UnitId(1), holding_register_response(0x002A),),
            CompletionOutcome::UnknownOrDuplicate
        );
        assert_eq!(manager.pending_count(), 0);
    }
}
