//! The rules that a configuration has to follow, apart from its form.

use std::collections::BTreeMap;

use rusty_modbus_types::{MAX_PDU_SIZE, UnitId};

use crate::config::{
    CoilBlock, DeviceRestart, RegisterBlock, RegisterConfig, SimConfig, UnitConfig, UpdateMode,
};
use crate::error::{ConfigError, ConfigProblem};
use crate::fault::{Fault, FaultKind, windows_overlap};

type Checked = Result<(), ConfigError>;

/// The longest text that fits in an answer to 0x2B, type 0x0E. Before it come 7 bytes, and
/// the id and the length of the text (V1.1b3, §6.21).
const LONGEST_TEXT: usize = MAX_PDU_SIZE - 7 - 2;

pub(crate) fn error(place: impl Into<String>, problem: ConfigProblem) -> ConfigError {
    ConfigError {
        place: place.into(),
        problem,
    }
}

pub(crate) fn check(config: &SimConfig) -> Checked {
    if config.units.is_empty() {
        return Err(error("units", ConfigProblem::NoUnits));
    }
    for (index, unit) in config.units.iter().enumerate() {
        let place = format!("units[{index}]");
        if !unit.id.is_valid_slave() && !unit.id.is_tcp_device() {
            return Err(error(
                format!("{place}.id"),
                ConfigProblem::UnitId(unit.id.0),
            ));
        }
        if let Some(other) = config.units[..index].iter().position(|it| it.id == unit.id) {
            let with = format!("units[{other}]");
            return Err(error(
                format!("{place}.id"),
                ConfigProblem::DuplicateUnit { with },
            ));
        }
        check_unit(&place, unit)?;
    }
    if let Some(device) = config.device {
        let has = |id| config.units.iter().any(|unit| unit.id == id);
        if !has(device) {
            return Err(error("device", ConfigProblem::UnknownUnit(device.0)));
        }
        if !device.is_tcp_device() && has(UnitId(255)) {
            return Err(error("device", ConfigProblem::NotUnit255(device.0)));
        }
    }
    check_restarts(&config.restarts)
}

fn check_restarts(restarts: &[DeviceRestart]) -> Checked {
    for (index, restart) in restarts.iter().enumerate() {
        let place = restart_place(index);
        if restart.end <= restart.start {
            return Err(error(place, ConfigProblem::EndBeforeStart));
        }
        for (other, earlier) in restarts[..index].iter().enumerate() {
            if windows_overlap(
                (restart.start, Some(restart.end)),
                (earlier.start, Some(earlier.end)),
            ) {
                let with = restart_place(other);
                return Err(error(place, ConfigProblem::Contradiction { with }));
            }
        }
    }
    Ok(())
}

pub(crate) fn restart_place(index: usize) -> String {
    format!("restarts[{index}]")
}

fn check_unit(place: &str, unit: &UnitConfig) -> Checked {
    for (field, text) in [
        ("vendor_name", &unit.vendor_name),
        ("product_code", &unit.product_code),
        ("revision", &unit.revision),
    ] {
        if text.len() > LONGEST_TEXT {
            let problem = ConfigProblem::TextTooLong {
                bytes: text.len(),
                longest: LONGEST_TEXT,
            };
            return Err(error(format!("{place}.{field}"), problem));
        }
    }
    check_registers(&format!("{place}.registers"), &unit.registers)?;
    for (index, fault) in unit.faults.iter().enumerate() {
        let fault_place = |index| format!("{place}.faults[{index}]");
        check_fault(fault, &unit.registers)
            .map_err(|problem| error(fault_place(index), problem))?;
        if let Some(other) = unit.faults[..index]
            .iter()
            .position(|earlier| fault.contradicts(earlier))
        {
            let with = fault_place(other);
            return Err(error(
                fault_place(index),
                ConfigProblem::Contradiction { with },
            ));
        }
    }
    Ok(())
}

/// Checks one fault of a unit with these registers.
pub(crate) fn check_fault(fault: &Fault, registers: &RegisterConfig) -> Result<(), ConfigProblem> {
    fault.check()?;
    let has_values = [&registers.holding, &registers.input]
        .into_iter()
        .flatten()
        .any(|block| !block.values.is_empty());
    if matches!(fault.kind, FaultKind::WordOrder { .. }) && !has_values {
        return Err(ConfigProblem::NoValues);
    }
    Ok(())
}

fn check_registers(place: &str, registers: &RegisterConfig) -> Checked {
    let layout = |block: &RegisterBlock| (block.address, block.count, block.initial.len());
    let bit_layout = |block: &CoilBlock| (block.address, block.count, block.initial.len());
    for (table, blocks) in [("holding", &registers.holding), ("input", &registers.input)] {
        let place = format!("{place}.{table}");
        check_layout(&place, blocks.iter().map(layout))?;
        for (index, block) in blocks.iter().enumerate() {
            check_block(&format!("{place}[{index}]"), block)?;
        }
    }
    for (table, blocks) in [
        ("coils", &registers.coils),
        ("discrete_inputs", &registers.discrete_inputs),
    ] {
        check_layout(&format!("{place}.{table}"), blocks.iter().map(bit_layout))?;
    }
    Ok(())
}

fn check_block(place: &str, block: &RegisterBlock) -> Checked {
    if block.mode != UpdateMode::Static {
        let place = format!("{place}.mode");
        return Err(error(place, ConfigProblem::UnsupportedMode));
    }
    if block.min != 0 || block.max != u16::MAX {
        return Err(error(place, ConfigProblem::UnsupportedBounds));
    }

    let mut taken = Occupied::new(format!("{place}.values"));
    for (index, values) in block.values.iter().enumerate() {
        let fail = |problem| Err(error(format!("{place}.values[{index}]"), problem));
        if !matches!(values.registers, 2 | 4) {
            return fail(ConfigProblem::ValueSize(values.registers));
        }
        if values.count == 0 {
            return fail(ConfigProblem::Empty);
        }
        let start = u32::from(values.address);
        let end = start + u32::from(values.count) * u32::from(values.registers);
        let block_start = u32::from(block.address);
        if start < block_start || end > block_start + u32::from(block.count) {
            return fail(ConfigProblem::ValueOutsideRegisters);
        }
        taken.add(index, start, end)?;
    }
    Ok(())
}

/// Checks the address, the count and the number of initial values of each block in a table.
fn check_layout(place: &str, blocks: impl Iterator<Item = (u16, u16, usize)>) -> Checked {
    let mut taken = Occupied::new(place.to_owned());
    for (index, (address, count, initial)) in blocks.enumerate() {
        let fail = |problem| Err(error(format!("{place}[{index}]"), problem));
        if count == 0 {
            return fail(ConfigProblem::Empty);
        }
        if address.checked_add(count - 1).is_none() {
            return fail(ConfigProblem::PastLastAddress { address, count });
        }
        if initial > usize::from(count) {
            return fail(ConfigProblem::TooManyInitialValues {
                values: initial,
                count,
            });
        }
        let start = u32::from(address);
        taken.add(index, start, start + u32::from(count))?;
    }
    Ok(())
}

/// The address ranges of a list, to find two that overlap.
struct Occupied {
    place: String,
    /// The start and the end of each range with its index, in order of the start.
    ranges: BTreeMap<u32, (u32, usize)>,
}

impl Occupied {
    fn new(place: String) -> Self {
        Self {
            place,
            ranges: BTreeMap::new(),
        }
    }

    /// Adds the range from `start` up to but not including `end`.
    fn add(&mut self, index: usize, start: u32, end: u32) -> Checked {
        // The ranges so far do not overlap, so only the last one that starts before this
        // one ends can overlap it.
        if let Some((&other_start, &(other_end, other))) = self.ranges.range(..end).next_back()
            && start < other_end
        {
            let address = u16::try_from(start.max(other_start)).unwrap_or(u16::MAX);
            let with = format!("{}[{other}]", self.place);
            return Err(error(
                format!("{}[{index}]", self.place),
                ConfigProblem::Overlap { address, with },
            ));
        }
        self.ranges.insert(start, (end, index));
        Ok(())
    }
}
