//! What a client does around its core: it owns the connection, the clock and the callers.
//!
//! All state is behind one lock, which is held for a moment and never over an `await`.
//!
//! - A caller passes its request to the core, and writes the frame itself if no other one is
//!   being sent. Then it waits for its result.
//! - One task goes on with a frame that did not leave at once, reads, and keeps the time.
//!
//! The connection always gets the waker of the task, also if a caller polls it. So a caller can
//! vanish at any time, and the task still finishes the frame.

use std::any::Any;
use std::collections::VecDeque;
use std::future::{Future, poll_fn};
use std::io;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::task::{Context, Poll, Waker, ready};
use std::time::Duration;

use bytes::{Buf, Bytes, BytesMut};
use parking_lot::Mutex;
use rusty_modbus_codec::response::ExceptionResponse;
use rusty_modbus_core::client::{AttemptEnd, Error, Reason, Request, RequestId, SubmitError};
use rusty_modbus_core::time::Instant;
use rusty_modbus_tcp::OverTcp;
use rusty_modbus_types::{FunctionCode, MAX_TCP_ADU_SIZE, UNIT_ID_BROADCAST};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use tokio::net::TcpStream;
use tokio::task::unconstrained;
use tokio::time;
use tracing::{debug, trace, warn};

use crate::error::ClientError;
use crate::protocol::{FrameBuffer, Protocol, Step, core_time};
use crate::session::{SessionRetirementReason, SessionReuseVerdict};

/// How often the task reads in a row. If more is there, other tasks go first.
const READS_PER_TURN: usize = 32;
/// The size of a receive buffer, and the most that is held while an RTU frame is being sent.
const INPUT_SIZE: usize = 4_096;

/// What a client sends its frames over.
pub(crate) trait Connection: AsyncRead + AsyncWrite + Any + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Any + Send + Unpin> Connection for T {}

/// The TCP connection below, if there is one that the client can find.
fn socket(connection: &dyn Connection) -> Option<&TcpStream> {
    let connection: &dyn Any = connection;
    connection.downcast_ref().or_else(|| {
        let layer = connection.downcast_ref::<Box<dyn OverTcp>>()?;
        Some(layer.socket())
    })
}

/// Keeps a write that failed from leaving after the end of the connection.
///
/// The operating system goes on sending what it has taken, also after an ordinary close, and
/// even if the process has died. So before a write is handed over, the socket is told to drop
/// what it still has when it closes. That is a reset, and it can get lost, so all other
/// connections end in order.
///
/// What counts is whether the write may still be on this machine. TCP keeps the order, so any
/// answer to the same frame or to a later one shows that it is not.
#[derive(Default)]
struct LateWrites {
    /// How many frames have been sent.
    frames: u64,
    /// The last frame with a write that may still be here.
    last: Option<u64>,
    /// What `last` was before the frame that was sent last.
    before: Option<u64>,
    /// The socket is told to drop what it has.
    is_set: bool,
}

impl LateWrites {
    /// Notes a frame before it is sent, and returns its number.
    fn on_send(&mut self, is_write: bool, connection: Option<&dyn Connection>) -> u64 {
        self.frames += 1;
        self.before = self.last;
        if is_write {
            self.last = Some(self.frames);
        }
        self.apply(connection);
        self.frames
    }

    /// The peer has answered this frame.
    fn on_answer(&mut self, frame: u64, connection: Option<&dyn Connection>) {
        for write in [&mut self.last, &mut self.before] {
            *write = write.filter(|write| *write > frame);
        }
        self.apply(connection);
    }

    /// The frame that was sent last is done, because no answer is due. Its caller was told that
    /// it was sent, so it does not count. Those before it still do.
    fn on_done_without_answer(&mut self, connection: Option<&dyn Connection>) {
        self.last = self.before;
        self.apply(connection);
    }

    fn apply(&mut self, connection: Option<&dyn Connection>) {
        let is_set = self.last.is_some();
        if self.is_set == is_set {
            return;
        }
        self.is_set = is_set;
        if let Some(socket) = connection.and_then(socket) {
            // Tokio warns of other times than zero, because they block the thread.
            #[allow(deprecated)]
            let result = socket.set_linger(is_set.then_some(Duration::ZERO));
            if let Err(error) = result {
                // The connection has ended already.
                debug!(%error, "cannot choose how the connection closes");
            }
        }
    }
}

/// The times of a serial port, in which bytes can wait after they were written.
pub(crate) struct Port {
    /// How long one byte takes to leave.
    character_time: Duration,
    /// How long the line is silent after a frame that did not leave as a whole.
    quiet: Duration,
    /// When the last byte that was written leaves.
    empty_at: Instant,
    /// The next frame does not start before this.
    not_before: Instant,
}

impl Port {
    pub(crate) const fn new(character_time: Duration, quiet: Duration) -> Self {
        Self {
            character_time,
            quiet,
            empty_at: Instant::from_nanos(0),
            not_before: Instant::from_nanos(0),
        }
    }

    /// How long these bytes take to leave.
    pub(crate) fn time_for(&self, bytes: usize) -> Duration {
        let bytes = u32::try_from(bytes).unwrap_or(u32::MAX);
        self.character_time.saturating_mul(bytes)
    }

    fn wrote(&mut self, now: Instant, bytes: usize) {
        let time = core_time(self.time_for(bytes));
        self.empty_at = self.empty_at.max(now).saturating_add(time);
    }
}

/// How far the frame in the buffer is.
enum Sending {
    /// No frame is being sent.
    No,
    /// The bytes from `written` to `len` have not been written.
    Frame { written: usize, len: usize },
    /// All bytes have been written, but the stream or the port still has some.
    Rest,
    /// Writing failed. The core does not know yet.
    Failed(io::Error),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Running,
    /// No new requests. Those on their way have until this time.
    Draining(Instant),
    /// There is nothing left to do. The host did this, or else the connection ended.
    Ended {
        by_host: bool,
    },
}

/// A request that the core has, or whose caller has not picked up its result yet.
struct Call {
    request: RequestId,
    function_code: u8,
    is_write: bool,
    /// The number of the frame that was sent last for it.
    frame: u64,
    waker: Option<Waker>,
    answer: Bytes,
    outcome: Option<Result<(), ClientError>>,
}

/// A caller that waits until the core has a place.
struct Queued {
    ticket: u64,
    /// `None` once the caller was told that it is its turn.
    waker: Option<Waker>,
}

/// What waits until the lock is free, because it runs code of others. That code may use this
/// client.
///
/// It happens when this is dropped, in the order of the fields.
#[derive(Default)]
struct Afterwards {
    connection: Option<Box<dyn Connection>>,
    unused: Vec<Waker>,
    to_wake: ToWake,
}

impl Afterwards {
    fn wake(&mut self, waker: Option<Waker>) {
        if self.to_wake.first.is_none() {
            self.to_wake.first = waker;
        } else {
            self.to_wake.others.extend(waker);
        }
    }
}

/// Wakes them all when it is dropped. So a caller learns that its request is done, even if the
/// connection panics after that in the same turn.
#[derive(Default)]
struct ToWake {
    /// Mostly there is only this one, and then nothing is allocated.
    first: Option<Waker>,
    others: Vec<Waker>,
}

impl Drop for ToWake {
    fn drop(&mut self) {
        if let Some(waker) = self.first.take() {
            waker.wake();
        }
        for waker in self.others.drain(..) {
            waker.wake();
        }
    }
}

struct State {
    protocol: Protocol,
    has_retries: bool,
    phase: Phase,
    verdict: SessionReuseVerdict,
    connection: Option<Box<dyn Connection>>,
    /// How many wait to take the connection. After a clean shutdown it stays here for them.
    takers: usize,
    /// Only on a serial line.
    port: Option<Port>,
    sending: Sending,
    frame: FrameBuffer,
    input: BytesMut,
    /// The task does not read, because the core cannot use what is held.
    is_full: bool,
    calls: Vec<Option<Call>>,
    queue: VecDeque<Queued>,
    next_ticket: u64,
    late_writes: LateWrites,
    /// The peer has been told that nothing more comes, or is being told.
    is_ending: bool,
    /// What the write returned that ended the connection.
    send_error: Option<io::Error>,
    task: Option<Waker>,
    /// When the task looks at the clock next.
    alarm: Option<Instant>,
}

/// What the callers of a client share with its task.
pub(crate) struct Host {
    start: time::Instant,
    state: Mutex<State>,
}

impl Host {
    pub(crate) fn new(
        connection: Box<dyn Connection>,
        port: Option<Port>,
        protocol: Protocol,
        has_retries: bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            start: time::Instant::now(),
            state: Mutex::new(State {
                protocol,
                has_retries,
                phase: Phase::Running,
                verdict: SessionReuseVerdict::NotQuiescent,
                connection: Some(connection),
                takers: 0,
                port,
                sending: Sending::No,
                frame: [0; MAX_TCP_ADU_SIZE],
                input: BytesMut::with_capacity(INPUT_SIZE),
                is_full: false,
                calls: Vec::new(),
                queue: VecDeque::new(),
                next_ticket: 0,
                late_writes: LateWrites::default(),
                is_ending: false,
                send_error: None,
                task: None,
                alarm: None,
            }),
        })
    }

    fn now(&self) -> Instant {
        Instant::from_nanos(0).saturating_add(core_time(self.start.elapsed()))
    }

    /// A time that the clock does not have becomes one that is far away.
    fn clock_time(&self, time: Instant) -> time::Instant {
        const YEAR: Duration = Duration::from_hours(365 * 24);
        let time = Duration::from_nanos(time.as_nanos());
        self.start.checked_add(time).unwrap_or(self.start + YEAR)
    }

    /// Does `work` with the lock, and then what waits for the end of it, also after a panic.
    fn with_state<R>(&self, work: impl FnOnce(&mut State, &mut Afterwards) -> R) -> R {
        let mut afterwards = Afterwards::default();
        let result = work(&mut self.state.lock(), &mut afterwards);
        drop(afterwards);
        result
    }

    pub(crate) fn is_connected(&self) -> bool {
        self.state.lock().phase == Phase::Running
    }

    pub(crate) fn verdict(&self) -> SessionReuseVerdict {
        self.state.lock().verdict
    }

    pub(crate) fn retire(&self, reason: SessionRetirementReason) {
        self.state.lock().retire(reason);
    }

    /// How many requests the core has.
    pub(crate) fn active(&self) -> usize {
        self.state.lock().waiting().count()
    }

    /// Sends a request, and returns the answer that the core has checked. It is empty if no
    /// answer is due.
    pub(crate) fn exchange<'a>(&'a self, request: Request<'a>) -> Exchange<'a> {
        Exchange {
            host: self,
            request,
            at: At::Start,
        }
    }

    /// Takes no more requests. The task ends when those on their way are done, or after
    /// `limit`.
    pub(crate) fn seal(&self, limit: Duration) {
        let until = self.now().saturating_add(core_time(limit));
        self.with_state(|state, afterwards| {
            if state.phase == Phase::Running {
                state.phase = Phase::Draining(until);
                state.dismiss_queue(afterwards);
                afterwards.wake(state.task.clone());
            }
        });
    }

    /// Ends every request and drops the connection.
    pub(crate) fn abort(&self, reason: SessionRetirementReason) {
        let now = self.now();
        self.with_state(|state, afterwards| {
            if let Phase::Ended { .. } = state.phase {
                // After a clean shutdown, it can still be there for somebody who takes it.
                afterwards.connection = state.connection.take();
                state.retire(reason);
            } else {
                state.end(reason, now, afterwards);
                afterwards.wake(state.task.clone());
            }
        });
    }

    /// Lets the connection stay after a clean shutdown, until this is dropped.
    pub(crate) fn taker(&self) -> Taker<'_> {
        self.state.lock().takers += 1;
        Taker(self)
    }
}

/// Somebody who waits for the end of a client to take its connection.
pub(crate) struct Taker<'a>(&'a Host);

impl Taker<'_> {
    /// Takes the connection out of a client that has ended.
    pub(crate) fn take(self) -> Option<Box<dyn Connection>> {
        self.0.with_state(|state, _| state.connection.take())
    }
}

impl Drop for Taker<'_> {
    fn drop(&mut self) {
        self.0.with_state(|state, afterwards| {
            state.takers -= 1;
            if state.takers == 0 && matches!(state.phase, Phase::Ended { .. }) {
                afterwards.connection = state.connection.take();
            }
        });
    }
}

/// The task of a client.
pub(crate) fn run(host: Arc<Host>) -> impl Future<Output = ()> + Send + 'static {
    // This is not part of the future, because a runtime can drop a task that never ran.
    let guard = EndGuard(host);
    async move { read_and_keep_time(&guard.0).await }
}

/// Goes on until the connection or the client has ended.
async fn read_and_keep_time(host: &Host) {
    let mut alarm = pin!(time::sleep_until(host.start));
    // With the budget of a task, input that is there could look as if it was not, and a
    // request could then time out although its answer has come.
    unconstrained(poll_fn(|cx| {
        loop {
            let now = host.now();
            let is_elapsed = alarm.is_elapsed();
            let (has_ended, has_more, due) = host.with_state(|state, afterwards| {
                if state
                    .task
                    .as_ref()
                    .is_none_or(|task| !task.will_wake(cx.waker()))
                {
                    let unused = state.task.replace(cx.waker().clone());
                    afterwards.unused.extend(unused);
                }
                if is_elapsed {
                    state.alarm = None;
                }
                let has_more = state.turn(now, cx, afterwards);
                let due = state.due(now).filter(|due| state.is_before_alarm(*due));
                state.alarm = due.or(state.alarm);
                let has_ended = matches!(state.phase, Phase::Ended { .. });
                (has_ended, has_more, due)
            });
            if has_ended {
                return Poll::Ready(());
            }
            let has_rung = due.is_some_and(|due| {
                alarm.as_mut().reset(host.clock_time(due));
                alarm.as_mut().poll(cx).is_ready()
            });
            if has_more {
                cx.waker().wake_by_ref();
            }
            if has_more || !has_rung {
                return Poll::Pending;
            }
        }
    }))
    .await;
}

/// Ends the requests if the task panics, or if its runtime drops it.
struct EndGuard(Arc<Host>);

impl Drop for EndGuard {
    fn drop(&mut self) {
        let now = self.0.now();
        self.0.with_state(|state, afterwards| {
            if !matches!(state.phase, Phase::Ended { .. }) {
                state.end(
                    SessionRetirementReason::BackgroundTaskFailed,
                    now,
                    afterwards,
                );
            }
        });
    }
}

/// Where a caller is.
enum At {
    Start,
    /// It waits for a place, with this ticket.
    Queue(u64),
    /// The core has the request. This is its position in `calls`.
    Call(usize),
    /// It has its result.
    End,
}

/// One request, from its caller's side. If it is dropped, the request is cancelled.
#[must_use = "a future does nothing until it is awaited"]
pub(crate) struct Exchange<'a> {
    host: &'a Host,
    request: Request<'a>,
    at: At,
}

impl Future for Exchange<'_> {
    type Output = Result<Bytes, ClientError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let Self { host, request, at } = self.get_mut();
        host.with_state(|state, afterwards| {
            let submitted = match *at {
                At::Start => state.enter(host.now(), request, cx, afterwards),
                At::Queue(ticket) => state.advance(ticket, host.now(), request, cx, afterwards),
                At::Call(_) => Ok(None),
                At::End => panic!("a request was polled after its end"),
            };
            match submitted {
                Ok(None) => {}
                Ok(Some(next)) => *at = next,
                Err(error) => {
                    *at = At::End;
                    return Poll::Ready(Err(error));
                }
            }
            let At::Call(index) = *at else {
                return Poll::Pending;
            };
            let result = state.take_result(index, cx, afterwards);
            if result.is_ready() {
                *at = At::End;
            }
            result
        })
    }
}

impl Drop for Exchange<'_> {
    fn drop(&mut self) {
        if matches!(self.at, At::Start | At::End) {
            return;
        }
        let now = self.host.now();
        self.host.with_state(|state, afterwards| match self.at {
            At::Queue(ticket) => {
                afterwards.unused.extend(state.leave_queue(ticket));
                state.settle(now, afterwards);
            }
            At::Call(index) => {
                let call = state.calls[index].take();
                if let Some(call) = call.filter(|call| call.outcome.is_none()) {
                    afterwards.unused.extend(call.waker);
                    state.protocol.cancel(now, call.request);
                    state.act(now, afterwards);
                    state.settle(now, afterwards);
                }
            }
            At::Start | At::End => {}
        });
    }
}

// What a caller does.
impl State {
    /// Submits a new request, or puts its caller at the end of the queue.
    fn enter(
        &mut self,
        now: Instant,
        request: &Request<'_>,
        cx: &Context<'_>,
        afterwards: &mut Afterwards,
    ) -> Result<Option<At>, ClientError> {
        if self.phase != Phase::Running {
            return Err(ClientError::NotConnected);
        }
        if self.queue.is_empty()
            && let Some(index) = self.submit(now, request, afterwards)?
        {
            self.settle(now, afterwards);
            return Ok(Some(At::Call(index)));
        }
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        self.queue.push_back(Queued {
            ticket,
            waker: Some(cx.waker().clone()),
        });
        Ok(Some(At::Queue(ticket)))
    }

    /// Submits the request with this ticket if it is its turn.
    fn advance(
        &mut self,
        ticket: u64,
        now: Instant,
        request: &Request<'_>,
        cx: &Context<'_>,
        afterwards: &mut Afterwards,
    ) -> Result<Option<At>, ClientError> {
        match self.phase {
            Phase::Running => {}
            Phase::Ended { by_host: false } => return Err(ClientError::NotConnected),
            Phase::Draining(_) | Phase::Ended { by_host: true } => {
                return Err(ClientError::ShuttingDown {
                    sending_began: false,
                });
            }
        }
        let is_first = self
            .queue
            .front()
            .is_some_and(|first| first.ticket == ticket);
        if is_first {
            let submitted = self.submit(now, request, afterwards);
            if !matches!(submitted, Ok(None)) {
                afterwards.unused.extend(self.leave_queue(ticket));
                // If the core refuses the request, the next one can go.
                self.settle(now, afterwards);
                return submitted.map(|index| index.map(At::Call));
            }
        }
        if let Some(queued) = self.queue.iter_mut().find(|queued| queued.ticket == ticket) {
            afterwards
                .unused
                .extend(queued.waker.replace(cx.waker().clone()));
        }
        Ok(None)
    }

    fn leave_queue(&mut self, ticket: u64) -> Option<Waker> {
        let index = self
            .queue
            .iter()
            .position(|queued| queued.ticket == ticket)?;
        self.queue.remove(index)?.waker
    }

    /// Passes a request to the core, and starts to send it if the connection is free. Returns
    /// nothing if the core has no place.
    fn submit(
        &mut self,
        now: Instant,
        request: &Request<'_>,
        afterwards: &mut Afterwards,
    ) -> Result<Option<usize>, ClientError> {
        if let Protocol::Rtu(_) = self.protocol {
            // RTU has no request number. What has come before this request is not its answer.
            self.catch_up(now, afterwards);
        }
        let id = match self.protocol.submit(now, request) {
            Ok(id) => id,
            Err(SubmitError::Full) => return Ok(None),
            Err(SubmitError::Closed) => return Err(ClientError::NotConnected),
            Err(SubmitError::NoBroadcast { .. }) => {
                return Err(ClientError::BroadcastReadNotAllowed);
            }
            Err(error) => return Err(ClientError::Refused(error)),
        };
        let call = Call {
            request: id,
            function_code: request.pdu.first().copied().unwrap_or(0),
            is_write: !request.is_read(),
            frame: 0,
            waker: None,
            answer: Bytes::new(),
            outcome: None,
        };
        let index = self.calls.iter().position(Option::is_none);
        let index = index.unwrap_or_else(|| {
            self.calls.push(None);
            self.calls.len() - 1
        });
        self.calls[index] = Some(call);
        self.act(now, afterwards);
        Ok(Some(index))
    }

    /// Does what is due, in place of the task.
    fn catch_up(&mut self, now: Instant, afterwards: &mut Afterwards) {
        let task = self.task.clone();
        let mut cx = Context::from_waker(task.as_ref().unwrap_or(Waker::noop()));
        // With the budget of the caller's task, input that is there could look as if it was not.
        let turn = poll_fn(|cx| Poll::Ready(self.turn(now, cx, afterwards)));
        if pin!(unconstrained(turn)).poll(&mut cx) == Poll::Ready(true) {
            afterwards.wake(task);
        }
    }

    /// Takes the result of a request, or leaves the waker of its caller.
    fn take_result(
        &mut self,
        index: usize,
        cx: &Context<'_>,
        afterwards: &mut Afterwards,
    ) -> Poll<Result<Bytes, ClientError>> {
        let call = self.calls[index].as_mut().expect("the caller has not left");
        if let Some(outcome) = call.outcome.take() {
            let answer = std::mem::take(&mut call.answer);
            self.calls[index] = None;
            return Poll::Ready(outcome.map(|()| answer));
        }
        if call
            .waker
            .as_ref()
            .is_none_or(|waker| !waker.will_wake(cx.waker()))
        {
            afterwards
                .unused
                .extend(call.waker.replace(cx.waker().clone()));
        }
        Poll::Pending
    }
}

// What the task does.
impl State {
    /// Does all that is due, in the order that the core asks for: the end of sending, then what
    /// was received, then the deadlines. Returns whether there may be more to read.
    fn turn(&mut self, now: Instant, cx: &mut Context<'_>, afterwards: &mut Afterwards) -> bool {
        self.write(now);
        let has_more = self.read(now, cx, afterwards);
        self.report_failure(now);
        if self.protocol.next_deadline().is_some_and(|due| due <= now) {
            self.protocol.on_deadline(now);
        }
        self.act(now, afterwards);
        if let Phase::Draining(until) = self.phase {
            self.drain(until, now, cx, afterwards);
        }
        self.wake_first(afterwards);
        // The buffer was full, so nothing was read. Now there is room again.
        has_more || (self.is_full && self.input.len() < INPUT_SIZE)
    }

    /// Reads what is there, and passes it to the core.
    fn read(&mut self, now: Instant, cx: &mut Context<'_>, afterwards: &mut Afterwards) -> bool {
        for _ in 0..READS_PER_TURN {
            self.is_full = self.input.len() >= INPUT_SIZE;
            if self.is_full || !self.protocol.is_open() {
                return false;
            }
            let Some(connection) = &mut self.connection else {
                return false;
            };
            if self.input.capacity() - self.input.len() < MAX_TCP_ADU_SIZE {
                self.input.reserve(INPUT_SIZE);
            }
            let read = pin!(connection.read_buf(&mut self.input)).poll(cx);
            let error = match read {
                Poll::Pending => return false,
                Poll::Ready(Ok(1..)) => {
                    self.pass_in(now);
                    continue;
                }
                Poll::Ready(Ok(0)) => None,
                Poll::Ready(Err(error)) => Some(error),
            };
            debug!(?error, "the connection has ended");
            // What was sent can have failed for the same reason, and that says more.
            self.report_failure(now);
            self.retire(match error {
                None => SessionRetirementReason::ReaderDisconnected,
                Some(_) => SessionRetirementReason::ReaderTransportFailed,
            });
            self.protocol.on_closed(now);
            self.close(false, afterwards);
            return false;
        }
        true
    }

    /// Reports that writing has failed. By then the core has all that came before.
    ///
    /// On a serial line, this waits until the bytes that the port has taken are out. The core
    /// counts the quiet time from then on.
    fn report_failure(&mut self, now: Instant) {
        if self.port.as_ref().is_some_and(|port| port.empty_at > now) {
            return;
        }
        if let Sending::Failed(_) = self.sending
            && let Sending::Failed(error) = std::mem::replace(&mut self.sending, Sending::No)
        {
            self.send_error = Some(error);
            self.protocol.on_send_failed(now);
        }
    }

    /// Ends the client once every request is done, or when the time for that is over.
    fn drain(
        &mut self,
        until: Instant,
        now: Instant,
        cx: &mut Context<'_>,
        afterwards: &mut Afterwards,
    ) {
        if self.waiting().next().is_none() && matches!(self.sending, Sending::No) {
            if !self.input.is_empty() {
                self.retire(SessionRetirementReason::UnknownOrDuplicateResponse);
            }
            let is_clean = self.verdict == SessionReuseVerdict::NotQuiescent;
            let is_wanted = is_clean && self.takers > 0 && !self.is_ending;
            if !is_wanted && self.end_stream(cx).is_pending() && until > now {
                return;
            }
            debug!("every request is done, and the client ends");
            self.phase = Phase::Ended { by_host: true };
            if is_clean {
                self.verdict = SessionReuseVerdict::ReuseEligible;
            }
            if !is_wanted {
                self.close(true, afterwards);
            }
        } else if until <= now {
            debug!("requests are still on their way, and the client ends");
            self.end(
                SessionRetirementReason::ShutdownDeadlineExceeded,
                now,
                afterwards,
            );
        }
    }
}

// What both do.
impl State {
    /// Tells the peer that nothing more comes. TLS has a message for that.
    fn end_stream(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        // A serial line has no end. And a write that failed must not leave with the message.
        if self.port.is_some() || self.late_writes.is_set {
            return Poll::Ready(());
        }
        let Some(connection) = &mut self.connection else {
            return Poll::Ready(());
        };
        self.is_ending = true;
        let result = ready!(Pin::new(&mut **connection).poll_shutdown(cx));
        if let Err(error) = result {
            debug!(%error, "the stream did not end in order");
        }
        Poll::Ready(())
    }

    /// The requests that have no result yet.
    fn waiting(&self) -> impl Iterator<Item = &Call> {
        self.calls
            .iter()
            .flatten()
            .filter(|call| call.outcome.is_none())
    }

    fn call(&mut self, request: RequestId) -> Option<&mut Call> {
        let mut calls = self.calls.iter_mut().flatten();
        calls.find(|call| call.request == request && call.outcome.is_none())
    }

    /// The first reason counts.
    fn retire(&mut self, reason: SessionRetirementReason) {
        if !matches!(self.verdict, SessionReuseVerdict::Retire(_)) {
            debug!(?reason, "the connection cannot be used again");
            self.verdict = SessionReuseVerdict::Retire(reason);
        }
    }

    /// Goes on with the frame that is being sent, and reports when it has left.
    fn write(&mut self, now: Instant) {
        let Some(connection) = &mut self.connection else {
            return;
        };
        // Whoever polls, the task goes on. Until it has run once, it has no waker, and then it
        // looks for itself.
        let mut cx = Context::from_waker(self.task.as_ref().unwrap_or(Waker::noop()));
        if self.port.as_ref().is_some_and(|port| port.not_before > now) {
            return;
        }
        while let Sending::Frame { written, len } = &mut self.sending {
            let rest = &self.frame[*written..*len];
            let error = match Pin::new(&mut **connection).poll_write(&mut cx, rest) {
                Poll::Pending => return,
                Poll::Ready(Ok(0)) => io::ErrorKind::WriteZero.into(),
                Poll::Ready(Ok(bytes)) => {
                    if let Some(port) = &mut self.port {
                        port.wrote(now, bytes);
                    }
                    *written += bytes;
                    if *written >= *len {
                        self.sending = Sending::Rest;
                    }
                    continue;
                }
                Poll::Ready(Err(error)) => error,
            };
            self.sending = Sending::Failed(error);
        }
        if !matches!(self.sending, Sending::Rest) {
            return;
        }
        let end = if let Some(port) = &self.port {
            // To flush a serial port blocks the thread, or does nothing.
            if port.empty_at > now {
                return;
            }
            port.empty_at
        } else {
            match Pin::new(&mut **connection).poll_flush(&mut cx) {
                Poll::Pending => return,
                Poll::Ready(Ok(())) => now,
                Poll::Ready(Err(error)) => {
                    self.sending = Sending::Failed(error);
                    return;
                }
            }
        };
        trace!("a request has left");
        self.sending = Sending::No;
        self.protocol.on_sent(end);
        // On RTU, the core used nothing of what came during sending.
        self.pass_in(now);
    }

    /// Passes in what was received, until the core uses nothing more.
    fn pass_in(&mut self, now: Instant) {
        while !self.input.is_empty() {
            let received = self.protocol.on_bytes(now, &self.input);
            if received.used == 0 {
                break;
            }
            let answer = received.answer;
            let answer = answer.map(|answer| (answer.request, answer.start, answer.pdu.len()));
            let (used, unknown) = (received.used, received.unknown);
            if let Some((request, start, len)) = answer {
                let mut pdu = self.input.split_to(used).freeze();
                pdu.truncate(start + len);
                pdu.advance(start);
                if let Some(call) = self.call(request) {
                    call.answer = pdu;
                }
            } else {
                self.input.advance(used);
            }
            // Only requests that get no answer have number 0. A device that takes unit 0 for
            // itself answers a broadcast, and that is no sign that the connection is out of
            // step. It can come late, when another client has the connection.
            if unknown.is_some_and(|answer| {
                (answer.transaction_id, answer.unit_id) != (0, UNIT_ID_BROADCAST)
            }) {
                warn!("an answer came that no request was waiting for");
                self.retire(SessionRetirementReason::UnknownOrDuplicateResponse);
            }
        }
    }

    /// Does what the core asks for, until there is nothing left.
    fn act(&mut self, now: Instant, afterwards: &mut Afterwards) {
        let mut closed = None;
        loop {
            match self.protocol.next_step(&mut self.frame) {
                Step::Send { request, len } => {
                    self.note_frame(request);
                    self.sending = Sending::Frame { written: 0, len };
                    self.write(now);
                }
                Step::StopSending => {
                    self.sending = Sending::No;
                    if let Some(port) = &mut self.port {
                        // What the port has taken still leaves, and must not touch the next
                        // frame.
                        port.not_before = port.empty_at.saturating_add(core_time(port.quiet));
                    }
                    // The core drops what came during sending.
                    self.pass_in(now);
                }
                Step::AttemptEnded(end) => {
                    self.note_end(&end);
                    if let Err(reason) = end.result {
                        debug!(attempt = end.attempt, %reason, "an attempt failed");
                        if let Some(reason) = SessionRetirementReason::of_attempt(reason) {
                            self.retire(reason);
                        }
                    }
                }
                Step::Done(request, result) => {
                    let outcome = result.map_err(|error| self.error(request, error));
                    if let Some(call) = self.call(request) {
                        call.outcome = Some(outcome);
                        let waker = call.waker.take();
                        afterwards.wake(waker);
                    }
                }
                Step::Close(reason) => {
                    warn!(%reason, "closing the connection");
                    closed = Some(reason);
                    self.close(false, afterwards);
                }
                Step::Idle => break,
            }
        }
        if let Some(reason) = closed {
            self.retire(SessionRetirementReason::of_close(reason));
        }
    }

    /// Prepares the connection for a frame that is about to be sent.
    fn note_frame(&mut self, request: RequestId) {
        // If the caller has left, the frame counts as a write.
        let is_write = self.call(request).is_none_or(|call| call.is_write);
        let connection = self.connection.as_deref();
        let frame = self.late_writes.on_send(is_write, connection);
        if let Some(call) = self.call(request) {
            call.frame = frame;
        }
    }

    /// Notes what the end of an attempt says about the frames before.
    fn note_end(&mut self, end: &AttemptEnd) {
        let Some(call) = self.call(end.request) else {
            return;
        };
        let (frame, has_answer) = (call.frame, !call.answer.is_empty());
        let connection = self.connection.as_deref();
        match end.result {
            Ok(()) if !has_answer => self.late_writes.on_done_without_answer(connection),
            Ok(()) | Err(Reason::Exception(_)) => self.late_writes.on_answer(frame, connection),
            Err(_) => {}
        }
    }

    /// What the caller of a failed request gets.
    fn error(&mut self, request: RequestId, error: Error) -> ClientError {
        let sending_began = error.sending_began();
        let last_error = match error.reason {
            Reason::NoAnswer | Reason::SendTimeout => ClientError::Timeout,
            Reason::NotSent => ClientError::NotSent,
            Reason::SendFailed => {
                let error = self.send_error.take();
                ClientError::SendFailed(error.unwrap_or(io::ErrorKind::BrokenPipe.into()))
            }
            Reason::Exception(exception_code) => {
                let function_code = self.call(request).map_or(0, |call| call.function_code);
                ClientError::Exception(ExceptionResponse {
                    function_code: FunctionCode::from_exception_raw(function_code),
                    exception_code,
                })
            }
            Reason::Closed(reason) => ClientError::Closed {
                reason,
                sending_began,
            },
            // A caller that gives up takes its call with it, so the host has ended this one.
            Reason::Cancelled => ClientError::ShuttingDown { sending_began },
            reason => ClientError::BadAnswer(reason),
        };
        if self.has_retries && error.repeatable {
            ClientError::RetriesExhausted {
                attempts: error.attempts,
                last_error: Box::new(last_error),
            }
        } else {
            last_error
        }
    }

    /// Ends every request, and then the client.
    fn end(&mut self, reason: SessionRetirementReason, now: Instant, afterwards: &mut Afterwards) {
        debug!(?reason, "the client ends");
        self.retire(reason);
        for index in 0..self.calls.len() {
            if let Some(call) = &self.calls[index] {
                self.protocol.cancel(now, call.request);
            }
        }
        self.protocol.on_closed(now);
        self.close(true, afterwards);
        self.act(now, afterwards);
    }

    /// Drops the connection. It is not shut down in order, because that could still send the
    /// rest of a frame.
    fn close(&mut self, by_host: bool, afterwards: &mut Afterwards) {
        let by_host = by_host || matches!(self.phase, Phase::Draining(_));
        self.phase = Phase::Ended { by_host };
        self.sending = Sending::No;
        self.input = BytesMut::new();
        if let Some(connection) = self.connection.take() {
            afterwards.connection = Some(connection);
        }
        self.dismiss_queue(afterwards);
    }

    /// Lets every caller in the queue find out that it is not its turn any more.
    fn dismiss_queue(&mut self, afterwards: &mut Afterwards) {
        for queued in self.queue.drain(..) {
            afterwards.wake(queued.waker);
        }
    }

    /// Tells the first caller in the queue if it is its turn.
    fn wake_first(&mut self, afterwards: &mut Afterwards) {
        if self.phase == Phase::Running
            && self.protocol.has_place()
            && let Some(first) = self.queue.front_mut()
        {
            afterwards.wake(first.waker.take());
        }
    }

    /// Tells the others what a caller has changed: the first one in the queue, and the task.
    fn settle(&mut self, now: Instant, afterwards: &mut Afterwards) {
        self.wake_first(afterwards);
        let is_due = self.due(now).is_some_and(|due| self.is_before_alarm(due));
        if is_due || self.phase != Phase::Running {
            afterwards.wake(self.task.clone());
        }
    }

    /// When the task has something to do, if nothing happens before.
    fn due(&self, now: Instant) -> Option<Instant> {
        let port = self.port.as_ref();
        let sending = match self.sending {
            Sending::No => None,
            Sending::Frame { .. } => port.map(|port| port.not_before).filter(|time| *time > now),
            Sending::Rest => port.map(|port| port.empty_at),
            Sending::Failed(_) => Some(port.map_or(now, |port| port.empty_at)),
        };
        let drain = match self.phase {
            Phase::Draining(until) => Some(until),
            Phase::Running | Phase::Ended { .. } => None,
        };
        let times = [self.protocol.next_deadline(), sending, drain];
        times.into_iter().flatten().min()
    }

    fn is_before_alarm(&self, due: Instant) -> bool {
        self.alarm.is_none_or(|alarm| due < alarm)
    }
}

#[cfg(test)]
mod tests {
    use super::LateWrites;

    #[test]
    fn a_write_that_is_answered_while_a_broadcast_leaves_does_not_count_again() {
        let mut writes = LateWrites::default();
        let write = writes.on_send(true, None);
        writes.on_send(true, None);
        writes.on_answer(write, None);
        assert!(writes.is_set, "the broadcast may still be here");
        writes.on_done_without_answer(None);
        assert!(!writes.is_set);
    }
}
