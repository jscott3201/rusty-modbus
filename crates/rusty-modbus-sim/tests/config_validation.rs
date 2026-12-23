//! The form of the configuration in JSON, and the rules that it has to follow.

mod common;

use std::fmt::Write;
use std::time::Duration;

use rusty_modbus_server::UnservedUnit;
use rusty_modbus_sim::config::{
    CoilBlock, DeviceRestart, RegisterBlock, UnitConfig, UpdateMode, WideValues,
};
use rusty_modbus_sim::{
    AfterRestart, ConfigProblem, Fault, ModbusSimulator, SimConfig, SimError, generic_io,
};
use rusty_modbus_types::{ExceptionCode, FunctionCode, UnitId};

const ONE: UnitId = UnitId(1);

fn ms(time: u64) -> Duration {
    Duration::from_millis(time)
}

/// The place and the problem in a configuration that is refused.
fn refused(config: SimConfig) -> (String, ConfigProblem) {
    match ModbusSimulator::from_config(config) {
        Err(SimError::Config(error)) => (error.place, error.problem),
        other => panic!("expected a configuration error, and got {other:?}"),
    }
}

fn accepted(config: SimConfig) {
    ModbusSimulator::from_config(config).unwrap();
}

/// A device with one unit that has these faults, and a value of two registers.
fn with_faults(faults: Vec<Fault>) -> SimConfig {
    let mut unit = generic_io(ONE);
    unit.registers.holding[0].values = vec![WideValues::new(0, 2)];
    unit.faults = faults;
    SimConfig::device(unit)
}

/// The message about a text that is refused for its form.
fn parse_error(json: &str) -> String {
    match ModbusSimulator::from_json(json) {
        Err(SimError::ConfigParse(message)) => message,
        other => panic!("expected a parser error for {json}, and got {other:?}"),
    }
}

/// A unit in JSON with a fault that has these fields.
fn json_fault(fields: &str) -> String {
    format!(r#"{{ "units": [{{ "id": 1, "faults": [{{ {fields} }}] }}] }}"#)
}

#[test]
fn the_examples_are_valid() {
    for json in [
        include_str!("../examples/basic.json"),
        include_str!("../examples/faults.json"),
    ] {
        ModbusSimulator::from_json(json).unwrap();
    }
}

#[test]
fn the_examples_in_the_readme_are_valid() {
    let readme = include_str!("../README.md");
    let mut kinds = Vec::new();
    for (_, rest) in readme
        .match_indices("```json\n")
        .map(|(at, tag)| readme.split_at(at + tag.len()))
    {
        let example = rest.split("```").next().unwrap();
        // Each one is a part of a file: a fault, a block of registers or a restart.
        let (block, faults, restarts) = if example.contains("\"type\"") {
            (
                r#"{ "address": 0, "count": 2, "values": [{ "address": 0, "registers": 2 }] }"#,
                example,
                "",
            )
        } else if example.contains("\"address\"") {
            (example, "", "")
        } else {
            (r#"{ "address": 0, "count": 1 }"#, "", example)
        };
        let json = format!(
            r#"{{ "units": [{{ "id": 1, "registers": {{ "holding": [{block}] }},
                "faults": [{faults}] }}], "restarts": [{restarts}] }}"#
        );
        let config: SimConfig = serde_json::from_str(&json).unwrap();
        kinds.extend(config.units[0].faults.iter().map(|fault| fault.kind));
        accepted(config);
    }
    assert_eq!(readme.matches("```json\n").count(), 8);
    assert_eq!(kinds.len(), 6);
}

#[test]
fn json_says_the_same_as_the_types() {
    let json = r#"{
        "listen_addr": "[::1]:1502",
        "device": 1,
        "unserved": "path_unavailable",
        "units": [{
            "id": 1,
            "note": "a note is only for people",
            "vendor_name": "V",
            "product_code": "P",
            "revision": "R",
            "registers": {
                "holding": [{
                    "note": "n",
                    "address": 1,
                    "count": 9,
                    "initial": [5],
                    "values": [{ "note": "n", "address": 2, "registers": 4, "count": 2 }]
                }],
                "coils": [{ "note": "n", "address": 3, "count": 2, "initial": [true] }]
            },
            "faults": [
                { "type": "silence", "trigger": { "function": 43 }, "note": "n" },
                { "type": "delay", "delay_ms": 5, "trigger": { "address": 6 } },
                { "type": "delay", "delay_ms": 5, "max_delay_ms": 9, "seed": 3,
                  "trigger": { "function": 3, "address": 700 } },
                { "type": "exception", "code": 6, "end_ms": 10 },
                { "type": "word_order", "end_ms": 10 },
                { "type": "word_order", "swap_bytes": true, "start_ms": 10, "end_ms": 20 },
                { "type": "restart", "end_ms": 5 },
                { "type": "restart", "start_ms": 5, "end_ms": 6, "registers": "initial" }
            ]
        }],
        "restarts": [
            { "end_ms": 7 },
            { "start_ms": 7, "end_ms": 8, "registers": "initial", "note": "n" }
        ]
    }"#;
    let note = || Some(String::from("n"));
    let mut unit = UnitConfig::new(ONE);
    unit.note = Some(String::from("a note is only for people"));
    unit.vendor_name = String::from("V");
    unit.product_code = String::from("P");
    unit.revision = String::from("R");
    let mut block = RegisterBlock::new(1, 9, [5]);
    block.note = note();
    let mut values = WideValues::new(2, 4);
    values.count = 2;
    values.note = note();
    block.values = vec![values];
    unit.registers.holding = vec![block];
    let mut coils = CoilBlock::new(3, 2, [true]);
    coils.note = note();
    unit.registers.coils = vec![coils];
    let mut silence = Fault::silence().on_function(FunctionCode::EncapsulatedInterfaceTransport);
    silence.note = note();
    unit.faults = vec![
        silence,
        Fault::delay(ms(5)).on_address(6),
        Fault::random_delay(ms(5), ms(9), 3)
            .on_function(FunctionCode::ReadHoldingRegisters)
            .on_address(700),
        Fault::exception(ExceptionCode::ServerDeviceBusy).ending_at(ms(10)),
        Fault::word_order().ending_at(ms(10)),
        Fault::word_and_byte_order()
            .starting_at(ms(10))
            .ending_at(ms(20)),
        Fault::restart(ms(0), ms(5), AfterRestart::Keep),
        Fault::restart(ms(5), ms(6), AfterRestart::Initial),
    ];
    let mut config = SimConfig::device(unit);
    config.listen_addr = "[::1]:1502".parse().unwrap();
    config.unserved = UnservedUnit::PathUnavailable;
    config.restarts = vec![
        DeviceRestart {
            start: ms(0),
            end: ms(7),
            registers: AfterRestart::Keep,
            note: None,
        },
        DeviceRestart {
            start: ms(7),
            end: ms(8),
            registers: AfterRestart::Initial,
            note: note(),
        },
    ];
    assert_eq!(serde_json::from_str::<SimConfig>(json).unwrap(), config);

    // What the types write, they also read.
    let written = serde_json::to_string(&config).unwrap();
    assert_eq!(serde_json::from_str::<SimConfig>(&written).unwrap(), config);

    let default: SimConfig = serde_json::from_str(r#"{ "units": [{ "id": 9 }] }"#).unwrap();
    assert_eq!(
        default,
        SimConfig::default().with(UnitConfig::new(UnitId(9)))
    );
}

#[test]
fn an_unknown_field_is_an_error_at_every_level() {
    let unit = |fields: &str| format!(r#"{{ "units": [{{ "id": 1, {fields} }}] }}"#);
    let block = |table, fields: &str| {
        unit(&format!(
            r#""registers": {{ "{table}": [{{ "address": 0, "count": 4, {fields} }}] }}"#
        ))
    };
    for json in [
        String::from(r#"{ "units": [{ "id": 1 }], "extra": 1 }"#),
        String::from(r#"{ "units": [{ "id": 1 }], "restarts": [{ "end_ms": 1, "extra": 1 }] }"#),
        unit(r#""extra": 1"#),
        unit(r#""registers": { "extra": [] }"#),
        block("holding", r#""extra": 1"#),
        block("input", r#""extra": 1"#),
        block("coils", r#""extra": 1"#),
        block("discrete_inputs", r#""extra": 1"#),
        block(
            "holding",
            r#""values": [{ "address": 0, "registers": 2, "extra": 1 }]"#,
        ),
        json_fault(r#""type": "silence", "extra": 1"#),
        json_fault(r#""type": "silence", "trigger": { "extra": 1 }"#),
    ] {
        let message = parse_error(&json);
        assert!(message.contains("unknown field `extra`"), "{message}");
        assert!(message.contains(" at line 1 column "), "{message}");
    }
}

#[test]
fn a_double_field_is_an_error_at_every_level() {
    let unit = |fields: &str| format!(r#"{{ "units": [{{ "id": 1, {fields} }}] }}"#);
    let block = |table, fields: &str| {
        unit(&format!(
            r#""registers": {{ "{table}": [{{ "address": 0, "count": 4, {fields} }}] }}"#
        ))
    };
    for (field, json) in [
        ("units", String::from(r#"{ "units": [], "units": [] }"#)),
        (
            "end_ms",
            String::from(r#"{ "units": [], "restarts": [{ "end_ms": 1, "end_ms": 1 }] }"#),
        ),
        ("id", unit(r#""id": 1"#)),
        (
            "holding",
            unit(r#""registers": { "holding": [], "holding": [] }"#),
        ),
        ("count", block("holding", r#""count": 4"#)),
        ("count", block("coils", r#""count": 4"#)),
        (
            "address",
            block(
                "input",
                r#""values": [{ "address": 0, "registers": 2, "address": 0 }]"#,
            ),
        ),
        (
            "type",
            json_fault(r#""type": "silence", "type": "silence""#),
        ),
        // One that is null is there all the same.
        (
            "note",
            json_fault(r#""type": "silence", "note": null, "note": "n""#),
        ),
        (
            "function",
            json_fault(r#""type": "silence", "trigger": { "function": 1, "function": 2 }"#),
        ),
    ] {
        let message = parse_error(&json);
        let expected = format!("duplicate field `{field}`");
        assert!(message.contains(&expected), "{message}");
        assert!(message.contains(" at line 1 column "), "{message}");
    }
}

#[test]
fn a_list_does_not_take_the_place_of_an_object() {
    let unit = |fields: &str| format!(r#"{{ "units": [{{ "id": 1, {fields} }}] }}"#);
    for json in [
        String::from(r#"["127.0.0.1:0", null, "ignore", [{ "id": 1 }]]"#),
        String::from(r#"{ "units": [[1]] }"#),
        String::from(r#"{ "units": [{ "id": 1 }], "restarts": [[0, 5]] }"#),
        unit(r#""registers": []"#),
        unit(r#""registers": { "holding": [[0, 1]] }"#),
        unit(r#""registers": { "input": [[0, 1]] }"#),
        unit(r#""registers": { "coils": [[0, 1]] }"#),
        unit(r#""registers": { "discrete_inputs": [[0, 1]] }"#),
        unit(r#""registers": { "input": [{ "address": 0, "count": 2, "values": [[0, 2]] }] }"#),
        unit(r#""faults": [["silence"]]"#),
        json_fault(r#""type": "silence", "trigger": []"#),
    ] {
        let message = parse_error(&json);
        let expected = "invalid type: sequence, expected an object at line 1 column ";
        assert!(message.starts_with(expected), "{json}: {message}");
    }
}

#[test]
fn a_fault_takes_only_the_fields_of_its_type() {
    let fields = [
        ("trigger", "{}", "silence delay exception"),
        ("delay_ms", "1", "delay"),
        ("max_delay_ms", "1", "delay"),
        ("seed", "1", "delay"),
        ("code", "1", "exception"),
        ("swap_bytes", "false", "word_order"),
        ("registers", "\"keep\"", "restart"),
    ];
    for (kind, needed) in [
        ("silence", &[][..]),
        ("delay", &["delay_ms"]),
        ("exception", &["code"]),
        ("word_order", &[]),
        ("restart", &["end_ms"]),
    ] {
        for (field, value, kinds) in fields {
            if kinds.split(' ').any(|it| it == kind) {
                continue;
            }
            let mut json = format!(r#""type": "{kind}", "{field}": {value}"#);
            for needed in needed {
                write!(json, r#", "{needed}": 1"#).unwrap();
            }
            let message = parse_error(&json_fault(&json));
            let expected = format!("a fault of type `{kind}` has no field `{field}` at line 1");
            assert!(message.starts_with(&expected), "{message}");
        }
        for needed in needed {
            let message = parse_error(&json_fault(&format!(r#""type": "{kind}""#)));
            let expected = format!("a fault of type `{kind}` needs `{needed}` at line 1");
            assert!(message.starts_with(&expected), "{message}");
        }
    }
    let message = parse_error(&json_fault(r#""delay_ms": 1"#));
    assert!(
        message.starts_with("missing field `type` at line 1"),
        "{message}"
    );
    let message = parse_error(&json_fault(r#""type": "delay", "delay_ms": 1, "seed": 1"#));
    assert!(
        message.starts_with("`seed` needs `max_delay_ms`"),
        "{message}"
    );
}

#[test]
fn a_wrong_value_is_an_error_with_its_place() {
    for (json, expected) in [
        (
            String::from("{\n  \"units\": [\n"),
            "EOF while parsing a list at line 3 column 0",
        ),
        (
            String::from("{ \"units\": [{ \"id\": 1 }] } {}"),
            "trailing characters at line 1",
        ),
        (String::from("{}"), "missing field `units` at line 1"),
        (
            String::from("{ \"units\": [{}] }"),
            "missing field `id` at line 1",
        ),
        (
            String::from("{ \"units\": [{ \"id\": 256 }] }"),
            "invalid value: integer `256`",
        ),
        (
            json_fault(r#""type": "corrupt""#),
            "unknown variant `corrupt`",
        ),
        (
            json_fault(r#""type": "exception", "code": 256"#),
            "invalid value: integer `256`",
        ),
        (
            json_fault(r#""type": "delay", "delay_ms": -1"#),
            "invalid value: integer `-1`",
        ),
        (
            json_fault(r#""type": "silence", "trigger": { "function": 0 }"#),
            "invalid value: integer `0`, expected a function code, 1 to 127",
        ),
        (
            json_fault(r#""type": "silence", "trigger": { "function": 128 }"#),
            "invalid value: integer `128`, expected a function code, 1 to 127",
        ),
        (
            json_fault(r#""type": "silence", "trigger": {}"#),
            "`trigger` needs `function` or `address`",
        ),
        (
            json_fault(r#""type": "silence", "trigger": { "function": null, "address": null }"#),
            "`trigger` needs `function` or `address`",
        ),
        (
            String::from(r#"{ "listen_addr": "nowhere", "units": [] }"#),
            "invalid socket address syntax at line 1",
        ),
        (
            String::from(r#"{ "unserved": "Ignore", "units": [] }"#),
            "unknown variant `Ignore`",
        ),
    ] {
        let message = parse_error(&json);
        assert!(message.starts_with(expected), "{message}");
        assert!(message.contains(" at line "), "{message}");
    }

    // The message names the line, and the error shows the message.
    let json = "{\n  \"units\": [{\n    \"id\": 1,\n    \"ID\": 2\n  }]\n}";
    let error = ModbusSimulator::from_json(json).unwrap_err().to_string();
    assert!(
        error.starts_with("config parse error: unknown field `ID`"),
        "{error}"
    );
    assert!(error.ends_with(" at line 4 column 8"), "{error}");
}

#[test]
fn the_units_have_different_ids_that_a_unit_can_have() {
    for id in [1, 247, 255] {
        accepted(SimConfig::device(generic_io(UnitId(id))));
    }
    for id in [0, 248, 254] {
        assert_eq!(
            refused(SimConfig::default().with(generic_io(UnitId(id)))),
            (String::from("units[0].id"), ConfigProblem::UnitId(id))
        );
    }
    let units = |ids: &[u8]| {
        ids.iter().fold(SimConfig::default(), |config, id| {
            config.with(UnitConfig::new(UnitId(*id)))
        })
    };
    let with = String::from("units[0]");
    assert_eq!(
        refused(units(&[1, 2, 1])),
        (
            String::from("units[2].id"),
            ConfigProblem::DuplicateUnit { with }
        )
    );
    assert_eq!(
        refused(units(&[])),
        (String::from("units"), ConfigProblem::NoUnits)
    );

    let device = |ids, device| SimConfig {
        device: Some(UnitId(device)),
        ..units(ids)
    };
    let place = || String::from("device");
    assert_eq!(
        refused(device(&[1, 2], 3)),
        (place(), ConfigProblem::UnknownUnit(3))
    );
    accepted(device(&[1, 2], 2));
    // The device itself answers 255, so that unit can only be the device.
    assert_eq!(
        refused(device(&[1, 255], 1)),
        (place(), ConfigProblem::NotUnit255(1))
    );
    accepted(device(&[1, 255], 255));
    accepted(units(&[1, 255]));
}

/// The number of characters is not the number of bytes, so the text is not ASCII.
#[tokio::test(start_paused = true)]
async fn a_text_of_the_identification_fits_in_an_answer() {
    type Text = fn(&mut UnitConfig) -> &mut String;
    let texts: [(&str, u8, Text); 3] = [
        ("vendor_name", 0, |unit| &mut unit.vendor_name),
        ("product_code", 1, |unit| &mut unit.product_code),
        ("revision", 2, |unit| &mut unit.revision),
    ];
    for (field, object, text) in texts {
        let config = |length| {
            let mut unit = UnitConfig::new(ONE);
            *text(&mut unit) = "\u{e9}".repeat(length / 2) + &"x".repeat(length % 2);
            SimConfig::default()
                .with(UnitConfig::new(UnitId(2)))
                .with(unit)
        };
        let (bytes, longest) = (245, 244);
        assert_eq!(
            refused(config(bytes)),
            (
                format!("units[1].{field}"),
                ConfigProblem::TextTooLong { bytes, longest }
            )
        );
        let mut simulator = ModbusSimulator::from_config(config(longest)).unwrap();
        simulator.start().await.unwrap();
        let request = [0x2B, 0x0E, 0x04, object];
        let answer = common::Wire::new(&simulator).ask(ONE, &request).await;
        let answer = answer.unwrap();
        assert_eq!((answer.len(), answer[0], answer[8]), (253, 0x2B, 244));
    }
}

/// Puts blocks of these addresses, counts and numbers of initial values in one table.
fn with_blocks(table: &str, blocks: &[(u16, u16, usize)]) -> SimConfig {
    let mut unit = UnitConfig::new(ONE);
    let registers: Vec<_> = blocks
        .iter()
        .map(|&(address, count, initial)| RegisterBlock::new(address, count, vec![1; initial]))
        .collect();
    let bits: Vec<_> = blocks
        .iter()
        .map(|&(address, count, initial)| CoilBlock::new(address, count, vec![true; initial]))
        .collect();
    match table {
        "holding" => unit.registers.holding = registers,
        "input" => unit.registers.input = registers,
        "coils" => unit.registers.coils = bits,
        "discrete_inputs" => unit.registers.discrete_inputs = bits,
        other => panic!("no table {other}"),
    }
    SimConfig::device(unit)
}

const TABLES: [&str; 4] = ["holding", "input", "coils", "discrete_inputs"];

#[test]
fn a_block_fits_in_its_table() {
    for table in TABLES {
        let place = format!("units[0].registers.{table}[1]");
        let refused = |block| refused(with_blocks(table, &[(0, 1, 1), block]));
        assert_eq!(refused((1, 0, 0)), (place.clone(), ConfigProblem::Empty));
        let (address, count) = (u16::MAX, 2);
        assert_eq!(
            refused((address, count, 0)),
            (
                place.clone(),
                ConfigProblem::PastLastAddress { address, count }
            )
        );
        let (values, count) = (3, 2);
        assert_eq!(
            refused((1, count, values)),
            (place, ConfigProblem::TooManyInitialValues { values, count })
        );
        accepted(with_blocks(table, &[(0, 1, 1), (u16::MAX, 1, 1)]));
    }
}

#[test]
fn blocks_of_one_table_do_not_overlap() {
    for table in TABLES {
        let place = |index| format!("units[0].registers.{table}[{index}]");
        for (blocks, address, with) in [
            (&[(10, 2, 0), (11, 2, 0)][..], 11, 0),
            (&[(11, 2, 0), (10, 2, 0)], 11, 0),
            (&[(10, 9, 0), (12, 2, 0)], 12, 0),
            (&[(12, 2, 0), (10, 9, 0)], 12, 0),
            (&[(0, 5, 0), (20, 5, 0), (3, 2, 0)], 3, 0),
            (&[(0, 5, 0), (20, 5, 0), (24, 9, 0)], 24, 1),
        ] {
            let with = place(with);
            assert_eq!(
                refused(with_blocks(table, blocks)),
                (
                    place(blocks.len() - 1),
                    ConfigProblem::Overlap { address, with }
                )
            );
        }
        accepted(with_blocks(table, &[(12, 2, 0), (10, 2, 0), (14, 1, 0)]));
    }
    // Each table has its own addresses.
    accepted(SimConfig::device(generic_io(ONE)));
}

#[test]
fn every_address_can_be_covered_by_adjacent_single_register_blocks() {
    let blocks: Vec<_> = (0..=u16::MAX).map(|address| (address, 1, 0)).collect();
    accepted(with_blocks("holding", &blocks));
}

#[test]
fn a_block_is_static() {
    for mode in [UpdateMode::Random, UpdateMode::Increment] {
        let mut config = SimConfig::device(generic_io(ONE));
        config.units[0].registers.input[0].mode = mode;
        let place = String::from("units[0].registers.input[0].mode");
        assert_eq!(refused(config), (place, ConfigProblem::UnsupportedMode));
    }
    for (min, max) in [(1, u16::MAX), (0, 1000)] {
        let mut config = SimConfig::device(generic_io(ONE));
        config.units[0].registers.holding[0].min = min;
        config.units[0].registers.holding[0].max = max;
        let place = String::from("units[0].registers.holding[0]");
        assert_eq!(refused(config), (place, ConfigProblem::UnsupportedBounds));
    }
}

#[test]
fn values_are_in_the_registers_of_their_block() {
    let config = |values: &[(u16, u8, u16)]| {
        let mut config = with_blocks("input", &[(10, 8, 0)]);
        config.units[0].registers.input[0].values = values
            .iter()
            .map(|&(address, registers, count)| WideValues {
                count,
                ..WideValues::new(address, registers)
            })
            .collect();
        config
    };
    let place = |index| format!("units[0].registers.input[0].values[{index}]");
    for values in [(9, 2, 1), (17, 2, 1), (10, 4, 3), (10, 2, u16::MAX)] {
        assert_eq!(
            refused(config(&[values])),
            (place(0), ConfigProblem::ValueOutsideRegisters)
        );
    }
    for size in [0, 1, 3, 8] {
        assert_eq!(
            refused(config(&[(10, size, 1)])),
            (place(0), ConfigProblem::ValueSize(size))
        );
    }
    assert_eq!(
        refused(config(&[(10, 2, 0)])),
        (place(0), ConfigProblem::Empty)
    );
    let (address, with) = (13, place(0));
    assert_eq!(
        refused(config(&[(10, 4, 1), (13, 2, 1)])),
        (place(1), ConfigProblem::Overlap { address, with })
    );
    accepted(config(&[(14, 2, 2), (10, 4, 1)]));
}

#[test]
fn a_fault_that_makes_no_sense_is_refused() {
    let place = || String::from("units[0].faults[0]");
    let no_address = ConfigProblem::Trigger("this function has no data address");
    let no_function = ConfigProblem::Trigger("a function code is 1 to 127");
    for (fault, problem) in [
        (
            Fault::silence().starting_at(ms(2)).ending_at(ms(1)),
            ConfigProblem::EndBeforeStart,
        ),
        (
            Fault::silence().starting_at(ms(2)).ending_at(ms(2)),
            ConfigProblem::EndBeforeStart,
        ),
        (
            Fault::random_delay(ms(2), ms(1), 0),
            ConfigProblem::DelayRange,
        ),
        (
            Fault {
                end: None,
                ..Fault::restart(ms(0), ms(1), AfterRestart::Keep)
            },
            ConfigProblem::NoEnd,
        ),
        (
            Fault::word_order().on_address(1),
            ConfigProblem::TriggerNotUsed,
        ),
        (
            Fault::restart(ms(0), ms(1), AfterRestart::Keep).on_function(FunctionCode::ReadCoils),
            ConfigProblem::TriggerNotUsed,
        ),
        (
            Fault::silence()
                .on_function(FunctionCode::ReportServerId)
                .on_address(1),
            no_address,
        ),
    ] {
        assert_eq!(refused(with_faults(vec![fault])), (place(), problem));
    }
    for code in [0, 0x80, 0xFF] {
        let fault = Fault::silence().on_function(FunctionCode::Custom(code));
        assert_eq!(
            refused(with_faults(vec![fault])),
            (place(), no_function.clone())
        );
    }
    let mut unit = generic_io(ONE);
    unit.faults = vec![Fault::word_order()];
    assert_eq!(
        refused(SimConfig::device(unit)),
        (place(), ConfigProblem::NoValues)
    );
}

#[test]
fn two_faults_do_not_contradict_each_other() {
    use ExceptionCode::{Acknowledge, ServerDeviceBusy};
    let busy = || Fault::exception(ServerDeviceBusy);
    let holding = FunctionCode::ReadHoldingRegisters;
    let down = |start, end| Fault::restart(ms(start), ms(end), AfterRestart::Keep);

    for (one, two) in [
        (Fault::silence(), busy()),
        (busy(), Fault::exception(Acknowledge)),
        (Fault::delay(ms(1)), Fault::delay(ms(2))),
        (
            Fault::random_delay(ms(1), ms(2), 1),
            Fault::random_delay(ms(1), ms(2), 1),
        ),
        (Fault::word_order(), Fault::word_and_byte_order()),
        (down(0, 10), down(9, 20)),
        (down(0, 10), down(0, 10)),
        // At the same time in a part of it, or for a part of the requests.
        (Fault::silence().ending_at(ms(5)), busy().starting_at(ms(4))),
        (Fault::silence().on_function(holding), busy()),
        (Fault::silence().on_function(holding), busy().on_address(1)),
        (
            Fault::silence().on_function(holding).on_address(10),
            busy().on_function(holding).on_address(134),
        ),
    ] {
        for faults in [vec![one.clone(), two.clone()], vec![two, one]] {
            let with = String::from("units[0].faults[0]");
            assert_eq!(
                refused(with_faults(faults)),
                (
                    String::from("units[0].faults[1]"),
                    ConfigProblem::Contradiction { with }
                )
            );
        }
    }

    for faults in [
        // The same twice is no contradiction, and a delay goes with every answer.
        vec![Fault::silence(), Fault::silence(), Fault::delay(ms(1))],
        vec![busy(), busy().on_address(1), Fault::delay(ms(1))],
        vec![Fault::word_order(), Fault::word_order(), busy()],
        vec![Fault::delay(ms(1)), Fault::delay(ms(1)).on_address(1)],
        // A unit that is off does nothing else.
        vec![Fault::silence(), down(0, 10), down(10, 20)],
        vec![
            busy(),
            Fault::word_order(),
            Fault::delay(ms(1)),
            down(0, 10),
        ],
        // One after the other, or for different requests.
        vec![Fault::silence().ending_at(ms(5)), busy().starting_at(ms(5))],
        vec![
            Fault::silence().on_function(holding),
            busy().on_function(FunctionCode::ReadCoils),
        ],
        vec![
            Fault::silence().on_function(holding).on_address(10),
            busy().on_function(holding).on_address(135),
        ],
    ] {
        accepted(with_faults(faults));
    }
}

#[test]
fn two_restarts_of_the_device_do_not_overlap() {
    let config = |times: &[(u64, u64)]| SimConfig {
        restarts: times
            .iter()
            .map(|&(start, end)| DeviceRestart {
                start: ms(start),
                end: ms(end),
                registers: AfterRestart::Keep,
                note: None,
            })
            .collect(),
        ..SimConfig::device(generic_io(ONE))
    };
    accepted(config(&[(10, 20), (0, 10)]));
    assert_eq!(
        refused(config(&[(10, 20), (5, 5)])),
        (String::from("restarts[1]"), ConfigProblem::EndBeforeStart)
    );
    let with = String::from("restarts[1]");
    assert_eq!(
        refused(config(&[(10, 20), (30, 40), (35, 50)])),
        (
            String::from("restarts[2]"),
            ConfigProblem::Contradiction { with }
        )
    );
}

#[test]
fn an_error_names_the_place_and_the_problem() {
    let config = with_faults(vec![
        Fault::silence(),
        Fault::exception(ExceptionCode::Acknowledge),
    ]);
    let error = ModbusSimulator::from_config(config).unwrap_err();
    assert_eq!(
        error.to_string(),
        "config error: units[0].faults[1]: contradicts units[0].faults[0] at the same time"
    );
}
