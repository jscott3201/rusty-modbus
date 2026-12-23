//! `ModbusSimulator` — a server whose units come from a configuration.

use std::cmp::Reverse;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use rusty_modbus_server::{
    DeviceIdentification, ModbusServer, ServerConfig, ServerError, Unit, Units,
};
use rusty_modbus_types::UnitId;
use tokio::io::DuplexStream;
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::task::TaskTracker;

use crate::check::{check, error, restart_place};
use crate::config::{DeviceRestart, SimConfig};
use crate::error::{ConfigProblem, SimError};
use crate::fault::{AfterRestart, windows_overlap};
use crate::memory;
use crate::object::Object;
use crate::unit::{SimulatedUnit, UnitStore};

/// The bytes that a connection in memory holds in each direction. This is more than 16
/// requests of the longest kind.
const MEMORY_CONNECTION_SIZE: usize = 8192;

/// A simulated Modbus/TCP device with one or more units.
///
/// [`unit`](Self::unit) gives access to the data and the faults of a unit, and
/// [`restart`](Self::restart) restarts the whole device.
pub struct ModbusSimulator {
    config: SimConfig,
    /// In the order of the configuration.
    units: Vec<SimulatedUnit>,
    running: Option<Running>,
}

struct Running {
    device: Arc<Device>,
    /// Does the restarts of the configuration. Dropping this ends the task.
    restarts: JoinSet<()>,
}

/// What a restart of the device needs. The task for those of the configuration has it too.
struct Device {
    server: ModbusServer<UnitStore>,
    units: Vec<SimulatedUnit>,
    started: Instant,
    /// The start and the end of each restart, with its place for an error.
    restarts: Mutex<Vec<(Duration, Duration, String)>>,
    /// The restarts that have begun. A stop waits for them.
    begun: TaskTracker,
}

impl Device {
    /// Ends all connections and refuses new ones for this time. Returns when that is done. It
    /// has a task of its own, so it is also done if the caller does not wait.
    async fn restart(self: &Arc<Self>, down: Duration, registers: AfterRestart) {
        let device = Arc::clone(self);
        let restart = self
            .begun
            .spawn(async move { device.go_down(down, registers).await });
        if let Err(error) = restart.await
            && let Ok(panic) = error.try_into_panic()
        {
            std::panic::resume_unwind(panic);
        }
    }

    async fn go_down(&self, down: Duration, registers: AfterRestart) {
        if registers == AfterRestart::Initial {
            let begin = Instant::now();
            // No request runs between the two calls, however short the restart is. So none
            // writes after the change, or reads before it.
            self.server.disconnect_for(Duration::MAX).await;
            for unit in &self.units {
                unit.reset();
            }
            let left = down.saturating_sub(begin.elapsed());
            self.server.disconnect_for(left).await;
        } else {
            self.server.disconnect_for(down).await;
        }
    }

    /// Does the restarts of the configuration. The next one is at the end of the list.
    async fn run(self: Arc<Self>, mut restarts: Vec<DeviceRestart>) {
        while let Some(restart) = restarts.pop() {
            tokio::time::sleep(restart.start.saturating_sub(self.started.elapsed())).await;
            self.begin(&restart).await;
        }
    }

    async fn begin(self: &Arc<Self>, restart: &DeviceRestart) {
        let down = restart.end.saturating_sub(self.started.elapsed());
        self.restart(down, restart.registers).await;
    }
}

impl ModbusSimulator {
    /// Creates a simulator from a configuration in JSON.
    ///
    /// # Errors
    ///
    /// Returns [`SimError::ConfigParse`] if this is not JSON, or has an unknown or a double
    /// field or a value of the wrong kind, and [`SimError::Config`] if the configuration
    /// contradicts itself.
    pub fn from_json(json: &str) -> Result<Self, SimError> {
        let Object(config) =
            serde_json::from_str(json).map_err(|error| SimError::ConfigParse(error.to_string()))?;
        Self::from_config(config)
    }

    /// Creates a simulator from a configuration.
    ///
    /// # Errors
    ///
    /// Returns [`SimError::Config`] if the configuration contradicts itself.
    pub fn from_config(config: SimConfig) -> Result<Self, SimError> {
        check(&config)?;
        let units = config.units.iter().enumerate();
        Ok(Self {
            units: units
                .map(|(index, unit)| SimulatedUnit::new(index, unit))
                .collect(),
            config,
            running: None,
        })
    }

    /// Starts to listen, and returns the bound address. The times of the configuration count
    /// from here.
    ///
    /// # Errors
    ///
    /// Returns [`SimError::Server`] if the address cannot be bound, or if the simulator
    /// already runs.
    pub async fn start(&mut self) -> Result<SocketAddr, SimError> {
        if self.running.is_some() {
            return Err(ServerError::AlreadyRunning.into());
        }
        let server_config = ServerConfig {
            listen_addr: self.config.listen_addr,
            ..ServerConfig::default()
        };
        // The first request can come before the server has returned.
        let started = Instant::now();
        self.set_clock(Some(started));
        let server = match ModbusServer::start(server_config, self.served_units()).await {
            Ok(server) => server,
            Err(error) => {
                self.set_clock(None);
                return Err(error.into());
            }
        };
        let address = server.local_addr();

        let mut restarts = self.config.restarts.clone();
        let device = Arc::new(Device {
            server,
            units: self.units.clone(),
            started,
            restarts: Mutex::new(
                (0..)
                    .zip(&restarts)
                    .map(|(index, it)| (it.start, it.end, restart_place(index)))
                    .collect(),
            ),
            begun: TaskTracker::new(),
        });
        restarts.sort_by_key(|restart| Reverse(restart.start));
        // A device that is not up yet at the start refuses the very first connection.
        if let Some(first) = restarts.pop_if(|first| first.start.is_zero()) {
            device.begin(&first).await;
        }
        let mut tasks = JoinSet::new();
        if !restarts.is_empty() {
            tasks.spawn(Arc::clone(&device).run(restarts));
        }
        self.running = Some(Running {
            device,
            restarts: tasks,
        });
        Ok(address)
    }

    fn set_clock(&self, started: Option<Instant>) {
        for unit in &self.units {
            unit.set_clock(started);
        }
    }

    fn served_units(&self) -> Units<UnitStore> {
        let units = || {
            self.config
                .units
                .iter()
                .zip(&self.units)
                .map(|(config, unit)| {
                    let texts = DeviceIdentification {
                        vendor_name: config.vendor_name.clone(),
                        product_code: config.product_code.clone(),
                        major_minor_revision: config.revision.clone(),
                        ..DeviceIdentification::default()
                    };
                    (config.id, Unit::new(unit.store(), texts))
                })
        };
        let device = units().find(|(id, _)| Some(*id) == self.config.device);
        let served = device.map_or_else(Units::new, |(id, unit)| Units::device(id, unit));
        units()
            .fold(served, |served, (id, unit)| served.with(id, unit))
            .on_unserved(self.config.unserved)
    }

    /// Stops the simulator, after the requests that are running.
    ///
    /// The units keep their data. A restart that has begun has its effect on it, and one that
    /// comes later has none. The faults are those of the configuration again.
    pub async fn stop(&mut self) {
        if let Some(running) = &mut self.running {
            running.restarts.shutdown().await;
            running.device.begun.close();
            running.device.begun.wait().await;
            running.device.server.stop().await;
            self.units.iter().for_each(SimulatedUnit::end);
        }
        self.running = None;
    }

    /// The unit with this id.
    ///
    /// # Errors
    ///
    /// Returns [`SimError::UnknownUnit`] if there is none.
    pub fn unit(&self, id: UnitId) -> Result<&SimulatedUnit, SimError> {
        self.units
            .iter()
            .find(|unit| unit.id() == id)
            .ok_or(SimError::UnknownUnit(id))
    }

    /// All units, in the order of the configuration.
    #[must_use]
    pub fn units(&self) -> &[SimulatedUnit] {
        &self.units
    }

    /// The time since the start, or `None` if the simulator does not run. The times of
    /// faults and restarts are counted like this.
    #[must_use]
    pub fn elapsed(&self) -> Option<Duration> {
        let running = self.running.as_ref()?;
        Some(running.device.started.elapsed())
    }

    /// Opens a connection in memory, and returns the client's end of it.
    ///
    /// The bytes on it are those of Modbus/TCP. The simulator treats it like any other
    /// connection. No bytes are ever on their way through the operating system, so this is
    /// the connection for a test that pauses the clock.
    ///
    /// # Errors
    ///
    /// Returns [`SimError::Refused`] while the device restarts or if it has too many
    /// connections, and [`SimError::NotRunning`] before the start.
    pub fn connect_in_memory(&self) -> Result<DuplexStream, SimError> {
        let (client, device) = tokio::io::duplex(MEMORY_CONNECTION_SIZE);
        let (sink, stream) = memory::halves(device);
        self.device()?.server.serve_connection(sink, stream)?;
        Ok(client)
    }

    /// Restarts the whole device now.
    ///
    /// All connections close at once, and requests that run get no answer. New connections
    /// are refused for the time `down`, and then the device is back on the same port. The
    /// faults of the units go on. This returns when the device is down. It also goes down if
    /// the caller does not wait for that.
    ///
    /// A client sees the close at once, as when the program in a device starts again. A device
    /// that has lost its power or its cable closes nothing, and its clients wait until their
    /// own time limits. A [silence](crate::Fault::silence) of all units is the nearest to
    /// that, although new connections still succeed.
    ///
    /// The simulator does not give up the port, so no other process can take it. The
    /// operating system therefore still completes the handshake of a new TCP connection.
    /// The client's connect succeeds, and the connection closes before any answer.
    ///
    /// # Errors
    ///
    /// Returns [`SimError::NotRunning`] before the start, and [`SimError::Config`] if
    /// another restart falls into that time.
    pub async fn restart(&self, down: Duration, registers: AfterRestart) -> Result<(), SimError> {
        let device = Arc::clone(self.device()?);
        {
            let mut restarts = device.restarts.lock();
            let start = device.started.elapsed();
            let end = start.saturating_add(down);
            if let Some((.., with)) = restarts.iter().find(|(other_start, other_end, _)| {
                windows_overlap((start, Some(end)), (*other_start, Some(*other_end)))
            }) {
                let with = with.clone();
                return Err(error("restart", ConfigProblem::Contradiction { with }).into());
            }
            restarts.retain(|(_, end, _)| *end > start);
            restarts.push((start, end, String::from("the restart before")));
        }
        device.restart(down, registers).await;
        Ok(())
    }

    fn device(&self) -> Result<&Arc<Device>, SimError> {
        let running = self.running.as_ref().ok_or(SimError::NotRunning)?;
        Ok(&running.device)
    }

    /// Get the bound address (only valid after `start()`).
    ///
    /// # Panics
    ///
    /// Panics if the server hasn't been started.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        let running = self.running.as_ref().expect("simulator not started");
        running.device.server.local_addr()
    }
}

impl std::fmt::Debug for ModbusSimulator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModbusSimulator")
            .field("units", &self.units)
            .field("running", &self.running.is_some())
            .finish_non_exhaustive()
    }
}
