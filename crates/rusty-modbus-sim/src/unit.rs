//! A unit while the simulator runs: its data, its faults and the time.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use futures_util::FutureExt;
use parking_lot::{Mutex, MutexGuard};
use rusty_modbus_core::server::{DeviceIdentification, refuse};
use rusty_modbus_server::{
    AsyncStore, BitTable, Bits, BitsMut, Destination, InMemoryStore, RegisterTable, Registers,
    RegistersMut, Reply, StoreConfig, StoreError, serve,
};
use rusty_modbus_types::{ExceptionCode, MAX_PDU_SIZE, UnitId};
use tokio::time::Instant;

use crate::check::{check_fault, error};
use crate::config::{RegisterBlock, RegisterConfig, UnitConfig};
use crate::error::{ConfigProblem, SimError};
use crate::fault::{AfterRestart, Fault, FaultKind};

/// One unit of a simulator, to change it while a test runs.
///
/// Clones are the same unit. A change counts from the next request on, also on a connection
/// that is open already. A request that the unit has started on ends as it began. Only a
/// restart loses the answers that a delay still holds back.
#[derive(Clone)]
pub struct SimulatedUnit(Arc<UnitStore>);

/// The number of a fault in its unit.
///
/// The faults of the configuration have their index in the list, and those that a test adds
/// have the numbers after that.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FaultId(u64);

impl fmt::Display for FaultId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl SimulatedUnit {
    /// Makes a unit of a configuration that has been checked. `index` is its place in there.
    pub(crate) fn new(index: usize, config: &UnitConfig) -> Self {
        let registers = config.registers.clone();
        Self(Arc::new(UnitStore {
            id: config.id,
            place: format!("units[{index}]"),
            state: Mutex::new(State {
                store: initial_store(&registers),
                order: Order::default(),
                started: None,
                restarts: 0,
                active: configured(&config.faults),
                next_id: config.faults.len() as u64,
            }),
            faults: config.faults.clone(),
            registers,
        }))
    }

    pub(crate) fn store(&self) -> Arc<UnitStore> {
        Arc::clone(&self.0)
    }

    /// The id of the unit.
    #[must_use]
    pub fn id(&self) -> UnitId {
        self.0.id
    }

    /// Adds a fault, which counts from the next request on.
    ///
    /// Its times are counted from the start of the simulator, as in the configuration. A
    /// start that has passed is the same as none. [`ModbusSimulator::elapsed`] gives the
    /// time that a fault for the next few seconds needs.
    ///
    /// [`ModbusSimulator::elapsed`]: crate::ModbusSimulator::elapsed
    ///
    /// # Errors
    ///
    /// Returns [`SimError::Config`] if the fault breaks a rule of the configuration, for
    /// example because it contradicts another fault of the unit. Nothing changes then.
    pub fn add_fault(&self, fault: Fault) -> Result<FaultId, SimError> {
        self.0.change(|state, now| {
            let place = || state.next_place(self.id());
            check_fault(&fault, &self.0.registers).map_err(|problem| error(place(), problem))?;
            let now = now.unwrap_or_default();
            if fault.is_over_at(now) {
                return Err(error(place(), ConfigProblem::AlreadyOver).into());
            }
            state.add(&self.0, fault, now)
        })
    }

    /// Takes a fault away. Returns whether the unit had it.
    #[expect(clippy::must_use_candidate, reason = "most callers know the answer")]
    pub fn remove_fault(&self, id: FaultId) -> bool {
        self.0.change(|state, _| {
            let before = state.active.len();
            state.active.retain(|active| active.id != id);
            state.active.len() < before
        })
    }

    /// Takes all faults away, also those of the configuration and those that would begin
    /// later. A unit that restarts is back at once.
    pub fn clear_faults(&self) {
        self.0.change(|state, _| state.active.clear());
    }

    /// The faults that the unit has now, also those that begin later.
    #[must_use]
    pub fn faults(&self) -> Vec<(FaultId, Fault)> {
        self.0.change(|state, now| {
            let now = now.unwrap_or_default();
            let faults = state.active.iter();
            faults
                .filter(|active| !active.fault.is_over_at(now))
                .map(|active| (active.id, active.fault.clone()))
                .collect()
        })
    }

    /// Restarts the unit now. It drops all requests for the time `down`, and then goes on
    /// with the faults that it has. Answers that a [delay](Fault::delay) still holds back are
    /// lost. Connections stay open.
    ///
    /// # Errors
    ///
    /// Returns [`SimError::NotRunning`] before the start, and [`SimError::Config`] if
    /// another restart of the unit falls into that time.
    pub fn restart(&self, down: Duration, registers: AfterRestart) -> Result<(), SimError> {
        self.0.change(|state, now| {
            let now = now.ok_or(SimError::NotRunning)?;
            let fault = Fault::restart(now, now.saturating_add(down), registers);
            state.add(&self.0, fault, now)?;
            Ok(())
        })
    }

    /// Sets a holding register to what a client then reads.
    ///
    /// Use [`Self::set_holding_registers`] for a value of several registers. With one call
    /// for each of them, a request can come in between and read half of the new value.
    ///
    /// In such a value, this is the register at that address in the word order of the moment.
    pub fn set_holding_register(&self, address: u16, value: u16) -> Result<(), SimError> {
        self.0
            .data(|store| store.set_holding_register(address, value))
    }

    /// Sets the holding registers from `address` on, in one step. A request sees either all
    /// of the new values or none.
    ///
    /// While a fault changes the word order, give the words of a value in that order.
    ///
    /// # Errors
    ///
    /// Returns [`SimError::Store`] if they go past the last address. Nothing changes then.
    pub fn set_holding_registers(&self, address: u16, values: &[u16]) -> Result<(), SimError> {
        self.0
            .data(|store| store.set_holding_registers(address, values))
    }

    /// Reads a holding register, for example to see what a client wrote.
    pub fn holding_register(&self, address: u16) -> Result<u16, SimError> {
        self.0.data(|store| store.holding_register(address))
    }

    /// Sets an input register to what a client then reads.
    ///
    /// Use [`Self::set_input_registers`] for a value of several registers. With one call for
    /// each of them, a request can come in between and read half of the new value.
    pub fn set_input_register(&self, address: u16, value: u16) -> Result<(), SimError> {
        self.0
            .data(|store| store.set_input_register(address, value))
    }

    /// Sets the input registers from `address` on, in one step, as
    /// [`Self::set_holding_registers`] does for the others.
    ///
    /// # Errors
    ///
    /// Returns [`SimError::Store`] if they go past the last address. Nothing changes then.
    pub fn set_input_registers(&self, address: u16, values: &[u16]) -> Result<(), SimError> {
        self.0
            .data(|store| store.set_input_registers(address, values))
    }

    /// Sets a coil.
    pub fn set_coil(&self, address: u16, value: bool) -> Result<(), SimError> {
        self.0.data(|store| store.set_coil(address, value))
    }

    /// Reads a coil, for example to see what a client wrote.
    pub fn coil(&self, address: u16) -> Result<bool, SimError> {
        self.0.data(|store| store.coil(address))
    }

    /// Sets a discrete input.
    pub fn set_discrete_input(&self, address: u16, value: bool) -> Result<(), SimError> {
        self.0
            .data(|store| store.set_discrete_input(address, value))
    }

    /// Starts the clock of the faults, or takes a start back that has failed.
    pub(crate) fn set_clock(&self, started: Option<Instant>) {
        self.0.state.lock().started = started;
    }

    /// Stops the clock, and goes back to the faults and the word order of the configuration.
    /// The data stays as the faults have left it until now.
    pub(crate) fn end(&self) {
        let (mut state, _) = self.0.lock();
        state.started = None;
        state.active = configured(&self.0.faults);
        state.set_order(Order::default(), &self.0.registers);
    }

    /// Gives all data its initial value, in the word order of the moment.
    pub(crate) fn reset(&self) {
        self.0.change(|state, _| state.reset(&self.0.registers));
    }
}

impl fmt::Debug for SimulatedUnit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SimulatedUnit")
            .field("id", &self.id().0)
            .field("faults", &self.faults())
            .finish_non_exhaustive()
    }
}

/// The store of a unit. It decides for each request whether, when and how it is answered.
pub(crate) struct UnitStore {
    id: UnitId,
    place: String,
    registers: RegisterConfig,
    /// The faults of the configuration.
    faults: Vec<Fault>,
    state: Mutex<State>,
}

/// All of this is under one lock, so a request sees no half of a change.
struct State {
    store: InMemoryStore,
    /// How the registers in `store` are ordered now, compared with the configuration.
    order: Order,
    /// `None` while the simulator does not run. No fault acts then.
    started: Option<Instant>,
    /// How many restarts have begun.
    restarts: u64,
    active: Vec<Active>,
    next_id: u64,
}

struct Active {
    id: FaultId,
    fault: Fault,
    random: Random,
    /// For a restart, whether it has begun.
    begun: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Order {
    swap_words: bool,
    swap_bytes: bool,
}

fn configured(faults: &[Fault]) -> Vec<Active> {
    (0..)
        .zip(faults)
        .map(|(id, fault)| Active::new(id, fault.clone()))
        .collect()
}

impl Active {
    fn new(id: u64, fault: Fault) -> Self {
        let seed = match fault.kind {
            FaultKind::Delay { seed, .. } => seed,
            _ => 0,
        };
        Self {
            id: FaultId(id),
            fault,
            random: Random(seed),
            begun: false,
        }
    }
}

impl UnitStore {
    /// The state of this moment, and the time since the start. What has begun or ended
    /// since the last call has its effect.
    fn lock(&self) -> (MutexGuard<'_, State>, Option<Duration>) {
        let mut state = self.state.lock();
        // The lock comes first, so that the time never goes back from one call to the next.
        let now = state.started.map(|started| started.elapsed());
        if let Some(now) = now {
            state.catch_up(now, &self.registers);
        }
        (state, now)
    }

    /// Does something for a test, and then hands the lock to a request that waits for it.
    /// A thread that changes a unit again and again would otherwise keep all requests out.
    fn change<T>(&self, change: impl FnOnce(&mut State, Option<Duration>) -> T) -> T {
        let (mut state, now) = self.lock();
        let result = change(&mut state, now);
        MutexGuard::unlock_fair(state);
        result
    }

    /// Reads or sets a value for a test.
    fn data<T>(
        &self,
        run: impl Fn(&InMemoryStore) -> Result<T, StoreError>,
    ) -> Result<T, SimError> {
        Ok(self.change(|state, _| run(&state.store))?)
    }

    /// Runs a request. The answer may still have to wait.
    fn run(
        &self,
        pdu: &[u8],
        destination: Destination,
        identification: Option<&DeviceIdentification<'_>>,
        answer: &mut [u8; MAX_PDU_SIZE],
    ) -> Option<Answered> {
        let (mut state, now) = self.lock();
        let effect = now.map_or_else(Effect::default, |now| state.effect(now, pdu));
        if effect.silent {
            return None;
        }
        let reply = match effect.exception {
            Some(code) => refuse(pdu, destination, code, answer),
            None => at_once(serve(
                &state.store,
                pdu,
                destination,
                identification,
                answer,
            )),
        }?;
        Some(Answered {
            reply,
            delay: effect.delay,
            restarts: state.restarts,
        })
    }
}

/// An answer that the unit has written.
struct Answered {
    reply: Reply,
    /// How long it has to wait.
    delay: Duration,
    /// How many restarts there were until then. One more loses the answer.
    restarts: u64,
}

/// What the faults do to one request.
#[derive(Default)]
struct Effect {
    silent: bool,
    exception: Option<ExceptionCode>,
    delay: Duration,
}

impl State {
    /// Lets every restart begin and every word order take effect whose time has come.
    ///
    /// Nobody can see the data between two calls, so it does not matter that this happens
    /// at the next look at it, and not at the time itself.
    fn catch_up(&mut self, now: Duration, registers: &RegisterConfig) {
        let mut reset = false;
        let mut order = Order::default();
        for active in &mut self.active {
            match active.fault.kind {
                FaultKind::Restart(after) if !active.begun && active.fault.start <= now => {
                    active.begun = true;
                    self.restarts += 1;
                    reset |= after == AfterRestart::Initial;
                }
                FaultKind::WordOrder { swap_bytes } if active.fault.acts_at(now) => {
                    order = Order {
                        swap_words: true,
                        swap_bytes,
                    };
                }
                _ => {}
            }
        }
        if reset {
            self.reset(registers);
        }
        self.set_order(order, registers);
    }

    fn reset(&mut self, registers: &RegisterConfig) {
        let order = std::mem::take(&mut self.order);
        self.store = initial_store(registers);
        self.set_order(order, registers);
    }

    /// Rearranges the registers of all values into this order.
    fn set_order(&mut self, order: Order, registers: &RegisterConfig) {
        let change = Order {
            swap_words: order.swap_words != self.order.swap_words,
            swap_bytes: order.swap_bytes != self.order.swap_bytes,
        };
        if change == Order::default() {
            return;
        }
        self.order = order;
        for (table, blocks) in [
            (RegisterTable::Holding, &registers.holding),
            (RegisterTable::Input, &registers.input),
        ] {
            for block in blocks {
                rearrange(&self.store, table, block, change);
            }
        }
    }

    /// What happens to a request that the unit starts on now.
    fn effect(&mut self, now: Duration, pdu: &[u8]) -> Effect {
        let mut effect = Effect::default();
        let applies =
            |active: &Active| active.fault.acts_at(now) && active.fault.trigger.matches(pdu);
        // This comes first, so that a request that is dropped takes no random delay.
        effect.silent = self.active.iter().any(|active| {
            matches!(
                active.fault.kind,
                FaultKind::Silence | FaultKind::Restart(_)
            ) && applies(active)
        });
        if effect.silent {
            return effect;
        }
        for active in &mut self.active {
            match active.fault.kind {
                FaultKind::Exception(code) if applies(active) => effect.exception = Some(code),
                FaultKind::Delay { min, max, .. } if applies(active) => {
                    effect.delay = active.random.between(min, max);
                }
                _ => {}
            }
        }
        effect
    }

    /// The name of the next fault in an error.
    fn next_place(&self, unit: UnitId) -> String {
        format!("unit {}, fault {}", unit.0, self.next_id)
    }

    /// Adds a fault that keeps the other rules, unless it contradicts one that is there.
    fn add(&mut self, unit: &UnitStore, fault: Fault, now: Duration) -> Result<FaultId, SimError> {
        // It cannot act on what has passed.
        let from_now = Fault {
            start: fault.start.max(now),
            ..fault.clone()
        };
        if let Some(other) = self
            .active
            .iter()
            .find(|active| from_now.contradicts(&active.fault))
        {
            let with = match usize::try_from(other.id.0) {
                Ok(index) if index < unit.faults.len() => {
                    format!("{}.faults[{index}]", unit.place)
                }
                _ => format!("unit {}, fault {}", unit.id.0, other.id),
            };
            let problem = ConfigProblem::Contradiction { with };
            return Err(error(self.next_place(unit.id), problem).into());
        }
        // One that a test has added and that is over does nothing any more.
        let configured = unit.faults.len() as u64;
        self.active
            .retain(|active| active.id.0 < configured || !active.fault.is_over_at(now));
        let id = self.next_id;
        self.next_id += 1;
        self.active.push(Active::new(id, fault));
        Ok(FaultId(id))
    }
}

/// The tables with the initial values, in the order of the configuration.
fn initial_store(registers: &RegisterConfig) -> InMemoryStore {
    const FITS: &str = "a checked block fits in its table";
    let store = InMemoryStore::new(StoreConfig::default());
    for block in &registers.holding {
        store
            .set_holding_registers(block.address, &block.initial)
            .expect(FITS);
    }
    for block in &registers.input {
        store
            .set_input_registers(block.address, &block.initial)
            .expect(FITS);
    }
    for block in &registers.coils {
        for (address, &value) in (block.address..=u16::MAX).zip(&block.initial) {
            store.set_coil(address, value).expect(FITS);
        }
    }
    for block in &registers.discrete_inputs {
        for (address, &value) in (block.address..=u16::MAX).zip(&block.initial) {
            store.set_discrete_input(address, value).expect(FITS);
        }
    }
    store
}

/// Changes the order of the words, of the bytes or of both in each value of a block.
fn rearrange(store: &InMemoryStore, table: RegisterTable, block: &RegisterBlock, change: Order) {
    const FITS: &str = "a checked value fits in its table";
    for values in &block.values {
        let size = u16::from(values.registers);
        for index in 0..values.count {
            let address = values.address + index * size;
            let mut value = [0; 8];
            let value = &mut value[..2 * usize::from(size)];
            at_once(store.read_registers(table, address, RegistersMut::from_be_bytes(value)))
                .expect(FITS);
            let (words, _) = value.as_chunks_mut::<2>();
            if change.swap_words {
                words.reverse();
            }
            if change.swap_bytes {
                for word in words {
                    word.reverse();
                }
            }
            for (address, word) in (address..=u16::MAX).zip(Registers::from_be_bytes(value).iter())
            {
                match table {
                    RegisterTable::Holding => store.set_holding_register(address, word),
                    RegisterTable::Input => store.set_input_register(address, word),
                }
                .expect(FITS);
            }
        }
    }
}

/// The result of a future that never waits, as those of [`InMemoryStore`].
fn at_once<F: Future>(future: F) -> F::Output {
    future
        .now_or_never()
        .expect("a store in memory does not wait")
}

/// `SplitMix64`. It is here and not from a crate so that a seed always gives the same
/// delays.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^ (mixed >> 31)
    }

    /// `min` and a random number of whole milliseconds, up to `max`.
    fn between(&mut self, min: Duration, max: Duration) -> Duration {
        let span = u64::try_from(max.saturating_sub(min).as_millis()).unwrap_or(u64::MAX);
        if span == 0 {
            return min;
        }
        let more = match span.checked_add(1) {
            Some(choices) => self.next() % choices,
            None => self.next(),
        };
        min.saturating_add(Duration::from_millis(more))
    }
}

/// The server only calls `respond`. The other methods are those of the store in memory.
#[expect(
    clippy::unused_async_trait_impl,
    reason = "each call must run when its future is awaited, not when the future is made"
)]
impl AsyncStore for UnitStore {
    async fn respond(
        &self,
        pdu: &[u8],
        destination: Destination,
        identification: Option<&DeviceIdentification<'_>>,
        answer: &mut [u8; MAX_PDU_SIZE],
    ) -> Option<Reply> {
        let answered = self.run(pdu, destination, identification, answer)?;
        if !answered.delay.is_zero() {
            tokio::time::sleep(answered.delay).await;
            if self.lock().0.restarts != answered.restarts {
                return None;
            }
        }
        Some(answered.reply)
    }

    async fn read_bits(
        &self,
        table: BitTable,
        address: u16,
        values: BitsMut<'_>,
    ) -> Result<(), ExceptionCode> {
        at_once(self.lock().0.store.read_bits(table, address, values))
    }

    async fn read_registers(
        &self,
        table: RegisterTable,
        address: u16,
        values: RegistersMut<'_>,
    ) -> Result<(), ExceptionCode> {
        at_once(self.lock().0.store.read_registers(table, address, values))
    }

    async fn write_bits(&self, address: u16, values: Bits<'_>) -> Result<(), ExceptionCode> {
        at_once(self.lock().0.store.write_bits(address, values))
    }

    async fn write_registers(
        &self,
        address: u16,
        values: Registers<'_>,
    ) -> Result<(), ExceptionCode> {
        at_once(self.lock().0.store.write_registers(address, values))
    }
}
