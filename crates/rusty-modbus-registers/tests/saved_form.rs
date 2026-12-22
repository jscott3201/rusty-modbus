//! The saved form of a point, in JSON. Users keep these names in their files, so a
//! change here breaks them.

#![cfg(feature = "serde")]

mod support;

use rusty_modbus_registers::{
    ByteOrder, DataType, Number, Plausible, Point, PointFields, Reading, Scale, ScaleKind,
    ScaleRegister, Value, WordOrder,
};
use rusty_modbus_types::{Address, DataTable};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use support::{fields, integers, with};

fn load(json: &serde_json::Value) -> Result<Point, String> {
    serde_json::from_str(&json.to_string()).map_err(|error| error.to_string())
}

#[track_caller]
fn refused(json: &serde_json::Value, reason: &str) {
    let error = load(json).expect_err("this description must be refused");
    assert!(error.contains(reason), "{error}");
}

/// A holding register that states only what it must, plus the given fields.
fn register(data_type: &str, more: serde_json::Value) -> serde_json::Value {
    let mut point = json!({
        "table": "holding_register",
        "address": 0,
        "data_type": data_type,
        "word_order": "high_word_first",
        "byte_order": "high_byte_first",
    });
    let serde_json::Value::Object(more) = more else {
        panic!("fields must be an object");
    };
    point.as_object_mut().unwrap().extend(more);
    point
}

#[test]
fn every_spelling_is_the_one_in_the_adr() {
    #[track_caller]
    fn spelled<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(names: &[(T, &str)]) {
        for (value, name) in names {
            assert_eq!(serde_json::to_value(value).unwrap(), json!(name));
            assert_eq!(&serde_json::from_value::<T>(json!(name)).unwrap(), value);
        }
    }
    spelled(&[
        (DataTable::Coil, "coil"),
        (DataTable::DiscreteInput, "discrete_input"),
        (DataTable::InputRegister, "input_register"),
        (DataTable::HoldingRegister, "holding_register"),
    ]);
    spelled(&[
        (DataType::Bit, "bit"),
        (DataType::U16, "u16"),
        (DataType::I16, "i16"),
        (DataType::U32, "u32"),
        (DataType::I32, "i32"),
        (DataType::U64, "u64"),
        (DataType::I64, "i64"),
        (DataType::F32, "f32"),
        (DataType::F64, "f64"),
        (DataType::Text, "text"),
    ]);
    spelled(&[
        (WordOrder::HighWordFirst, "high_word_first"),
        (WordOrder::LowWordFirst, "low_word_first"),
    ]);
    spelled(&[
        (ByteOrder::HighByteFirst, "high_byte_first"),
        (ByteOrder::LowByteFirst, "low_byte_first"),
    ]);
    spelled(&[
        (ScaleKind::PowerOfTen, "power_of_ten"),
        (ScaleKind::Multiplier, "multiplier"),
    ]);
}

fn point_with_every_numeric_field() -> Point {
    Point::new(with(fields(DataType::U16), |it| {
        it.table = DataTable::InputRegister;
        it.address = Address(40);
        it.mask = Some(0x0FFF);
        it.scale = Some(with(Scale::new(), |it| {
            it.factor = 0.5;
            it.offset = -20.0;
            it.from_register = Some(with(
                ScaleRegister::new(
                    ScaleKind::PowerOfTen,
                    DataTable::HoldingRegister,
                    Address(45),
                    DataType::I16,
                    WordOrder::LowWordFirst,
                    ByteOrder::LowByteFirst,
                ),
                |it| it.not_available = Some(Number::Integer(-32768)),
            ));
        }));
        it.plausible = Some(Plausible::new(Number::Integer(0), Number::Float(230.1)));
        it.not_available = Some(Number::Integer(65535));
    }))
    .unwrap()
}

#[test]
fn a_point_with_every_numeric_field_is_saved_under_the_names_of_the_adr() {
    let point = point_with_every_numeric_field();
    let saved = concat!(
        r#"{"table":"input_register","address":40,"data_type":"u16","#,
        r#""word_order":"high_word_first","byte_order":"high_byte_first","mask":4095,"#,
        r#""scale":{"factor":0.5,"offset":-20.0,"from_register":{"kind":"power_of_ten","#,
        r#""table":"holding_register","address":45,"data_type":"i16","#,
        r#""word_order":"low_word_first","byte_order":"low_byte_first","#,
        r#""not_available":-32768}},"plausible":{"low":0,"high":230.1},"#,
        r#""not_available":65535}"#,
    );
    assert_eq!(serde_json::to_string(&point).unwrap(), saved);
    assert_eq!(serde_json::from_str::<Point>(saved).unwrap(), point);
}

#[test]
fn the_example_in_the_readme_loads_and_decodes() {
    let json = include_str!("../README.md")
        .split("```json")
        .nth(1)
        .and_then(|rest| rest.split("```").next())
        .unwrap();
    let point: Point = serde_json::from_str(json).unwrap();
    assert_eq!((point.count(), point.scale_register_count()), (1, 1));
    // -1234 with a power of -1
    assert_eq!(
        point.decode(&[0xFB2E], &[0xFFFF], &mut []),
        Ok(Reading::Good(Value::Float(-123.4)))
    );
}

#[test]
fn fields_that_do_not_apply_are_not_saved() {
    let coil = PointFields::new(DataTable::Coil, Address(3), DataType::Bit);
    let saved = r#"{"table":"coil","address":3,"data_type":"bit"}"#;
    assert_eq!(
        serde_json::to_string(&Point::new(coil).unwrap()).unwrap(),
        saved
    );
    assert_eq!(
        serde_json::from_str::<Point>(saved).unwrap().fields(),
        &coil
    );

    let text = support::text(8, support::ORDERS[3]);
    let saved = concat!(
        r#"{"table":"holding_register","address":0,"data_type":"text","length":8,"#,
        r#""word_order":"low_word_first","byte_order":"low_byte_first"}"#,
    );
    assert_eq!(serde_json::to_string(&text).unwrap(), saved);
    assert_eq!(serde_json::from_str::<Point>(saved).unwrap(), text);
}

#[test]
fn integers_of_64_bits_stay_exact() {
    for (data_type, low, high) in [
        (DataType::U64, 0, i128::from(u64::MAX)),
        (DataType::I64, i128::from(i64::MIN), i128::from(i64::MAX)),
    ] {
        for not_available in [low, low + 1, high - 1, high] {
            let point = Point::new(with(fields(data_type), |it| {
                it.plausible = Some(integers(low + 1, high - 1));
                it.not_available = Some(Number::Integer(not_available));
            }))
            .unwrap();
            let saved = serde_json::to_string(&point).unwrap();
            assert!(saved.contains(&format!(r#""not_available":{not_available}"#)));
            assert_eq!(serde_json::from_str::<Point>(&saved).unwrap(), point);
        }
    }
    let saved = register("u64", json!({"mask": u64::MAX}));
    assert_eq!(load(&saved).unwrap().fields().mask, Some(u64::MAX));
}

#[test]
fn a_number_in_a_file_may_be_an_integer_or_a_float() {
    let point = load(&register(
        "f32",
        json!({
            "scale": {"factor": 2},
            "plausible": {"low": -5, "high": 5.5},
            "not_available": -9999,
        }),
    ))
    .unwrap();
    let fields = point.fields();
    assert_eq!(
        fields.scale,
        Some(with(Scale::new(), |it| {
            it.factor = 2.0;
            it.offset = 0.0;
        }))
    );
    assert_eq!(fields.plausible.unwrap().low, Number::Integer(-5));
    assert_eq!(fields.plausible.unwrap().high, Number::Float(5.5));
    assert_eq!(fields.not_available, Some(Number::Integer(-9999)));

    refused(
        &register("u16", json!({"not_available": "65535"})),
        "expected a number",
    );
    refused(
        &register("u16", json!({"not_available": 65535.0})),
        "`not_available` is out of range",
    );
}

#[test]
fn a_scale_without_fields_multiplies_by_1_and_adds_0() {
    let point = load(&register("u16", json!({"scale": {}}))).unwrap();
    assert_eq!(point.fields().scale, Some(Scale::default()));
    assert_eq!(
        support::read(&point, &[7]),
        Reading::Good(Value::Float(7.0))
    );
}

#[test]
fn refuses_names_that_this_release_does_not_know() {
    refused(
        &register("u16", json!({"unit": "V"})),
        "unknown field `unit`",
    );
    refused(
        &register("u16", json!({"scale": {"gain": 2}})),
        "unknown field `gain`",
    );
    refused(
        &register("u16", json!({"plausible": {"low": 0, "high": 1, "mid": 0}})),
        "unknown field `mid`",
    );
    let mut from_register = register("i16", json!({"kind": "power_of_ten"}));
    let scaled =
        |from: &serde_json::Value| register("u16", json!({"scale": {"from_register": from}}));
    assert!(load(&scaled(&from_register)).is_ok());
    // A point has these, and a scale register does not.
    for (field, value) in [
        ("mask", json!(1)),
        ("scale", json!({})),
        ("length", json!(1)),
    ] {
        from_register[field] = value;
        refused(&scaled(&from_register), "unknown field");
        from_register.as_object_mut().unwrap().remove(field);
    }

    refused(&register("u48", json!({})), "unknown variant `u48`");
    refused(
        &register("u16", json!({"word_order": "big_endian"})),
        "unknown variant `big_endian`",
    );
    refused(
        &register("u16", json!({"byte_order": "HighByteFirst"})),
        "unknown variant `HighByteFirst`",
    );
    // Release 0.2.0 spelled the tables like this.
    refused(
        &register("u16", json!({"table": "HoldingRegister"})),
        "unknown variant `HoldingRegister`",
    );
}

#[test]
fn refuses_fields_that_do_not_apply() {
    let coil = json!({"table": "coil", "address": 0, "data_type": "bit"});
    assert!(load(&coil).is_ok());
    for (field, value) in [
        ("length", json!(1)),
        ("word_order", json!("high_word_first")),
        ("byte_order", json!("high_byte_first")),
        ("mask", json!(1)),
        ("scale", json!({})),
        ("plausible", json!({"low": 0, "high": 1})),
        ("not_available", json!(1)),
    ] {
        let mut coil = coil.clone();
        coil[field] = value;
        refused(&coil, &format!("`{field}` does not apply"));
    }
    refused(
        &register("i16", json!({"mask": 1})),
        "`mask` does not apply",
    );
    refused(
        &register("u16", json!({"length": 1})),
        "`length` does not apply",
    );
    refused(
        &register("text", json!({"length": 1, "scale": {}})),
        "`scale` does not apply",
    );
    refused(
        &register(
            "bit",
            json!({"mask": 1, "plausible": {"low": 0, "high": 1}}),
        ),
        "`plausible` does not apply",
    );
}

#[test]
fn refuses_what_is_missing_repeated_or_wrong() {
    for field in ["table", "address", "data_type", "word_order", "byte_order"] {
        let mut point = register("u16", json!({}));
        point.as_object_mut().unwrap().remove(field);
        refused(&point, field);
    }
    refused(&register("text", json!({})), "needs `length`");
    refused(&register("bit", json!({})), "needs `mask`");
    for bound in ["low", "high"] {
        refused(
            &register("u16", json!({"plausible": {bound: 0}})),
            "missing field",
        );
    }
    for field in [
        "kind",
        "table",
        "address",
        "data_type",
        "word_order",
        "byte_order",
    ] {
        let mut from_register = register("i16", json!({"kind": "multiplier"}));
        from_register.as_object_mut().unwrap().remove(field);
        refused(
            &register("u16", json!({"scale": {"from_register": from_register}})),
            &format!("missing field `{field}`"),
        );
    }

    refused(
        &register("u16", json!({"scale": {"factor": 0}})),
        "`scale.factor` is 0",
    );
    refused(
        &register("u16", json!({"plausible": {"low": 2, "high": 1}})),
        "above",
    );
    refused(
        &register("u32", json!({"address": 65535})),
        "past address 65535",
    );
    refused(&register("u16", json!({"address": 65536})), "65536");
    refused(&register("u16", json!({"mask": 5})), "`mask`");

    let repeated = r#"{"table":"coil","address":0,"address":1,"data_type":"bit"}"#;
    let error = serde_json::from_str::<Point>(repeated).unwrap_err();
    assert!(error.to_string().contains("duplicate field"), "{error}");
}

const REGISTER_YAML: &str = "
table: holding_register
address: 0
data_type: u16
word_order: high_word_first
byte_order: high_byte_first
";

#[test]
fn refuses_a_field_without_a_value_in_json() {
    // Each of these loads without the field, or with a value in it.
    let scaled = |scale| register("u16", json!({"scale": scale}));
    let from_register = |more| scaled(json!({"from_register": register("i16", more)}));
    for (point, path) in [
        (register("u16", json!({})), "/length"),
        (register("u16", json!({})), "/word_order"),
        (register("u16", json!({})), "/byte_order"),
        (register("u16", json!({})), "/mask"),
        (register("i16", json!({})), "/mask"),
        (register("u16", json!({})), "/scale"),
        (register("u16", json!({})), "/plausible"),
        (register("u16", json!({})), "/not_available"),
        (register("text", json!({"length": 1})), "/length"),
        (
            json!({"table": "coil", "address": 0, "data_type": "bit"}),
            "/mask",
        ),
        (scaled(json!({})), "/scale/factor"),
        (scaled(json!({})), "/scale/offset"),
        (scaled(json!({})), "/scale/from_register"),
        (
            from_register(json!({"kind": "multiplier"})),
            "/scale/from_register/not_available",
        ),
    ] {
        load(&point).unwrap();
        let (parent, field) = path.rsplit_once('/').unwrap();
        let mut without_value = point;
        without_value.pointer_mut(parent).unwrap()[field] = json!(null);
        let loaded = load(&without_value);
        assert!(loaded.is_err(), "{path} loads as {loaded:?}");
    }
}

/// RON writes an optional field that is there as `Some(..)`. The other formats write
/// only what is inside.
#[test]
fn a_format_that_marks_optional_fields_loads_what_it_saved() {
    let text = Point::new(with(fields(DataType::Text), |it| it.length = Some(8))).unwrap();
    for point in [point_with_every_numeric_field(), text] {
        let saved = ron::to_string(&point).unwrap();
        assert!(saved.contains("Some("), "{saved}");
        assert_eq!(ron::from_str::<Point>(&saved), Ok(point), "{saved}");

        let first = saved.find("word_order:Some(high_word_first)").unwrap();
        let empty = format!(
            "{}word_order:None{}",
            &saved[..first],
            &saved[first + "word_order:Some(high_word_first)".len()..]
        );
        assert!(ron::from_str::<Point>(&empty).is_err(), "{empty}");
    }
}

#[test]
fn refuses_a_key_without_a_value_in_yaml() {
    let load = |yaml: &str| serde_yaml_ng::from_str::<Point>(yaml);
    assert!(load(REGISTER_YAML).is_ok());
    assert!(load(&format!("{REGISTER_YAML}scale: {{}}\n")).is_ok());
    for lines in [
        "length:",
        "mask:",
        "scale:",
        "plausible:",
        "not_available:",
        "not_available: ~",
        "scale:\n  factor:",
        "scale:\n  offset:",
        "scale:\n  factor: 0.1\n  from_register:",
        "plausible:\n  low: 0\n  high:",
    ] {
        let point = load(&format!("{REGISTER_YAML}{lines}\n"));
        assert!(point.is_err(), "{lines:?} loads as {point:?}");
    }
    for key in ["word_order", "byte_order"] {
        let empty = REGISTER_YAML
            .replace(&format!("{key}: high_word_first"), &format!("{key}:"))
            .replace(&format!("{key}: high_byte_first"), &format!("{key}:"));
        assert!(load(&empty).is_err(), "{key}");
    }
}

#[test]
fn a_flattened_point_is_checked_like_any_other() {
    #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
    struct Tag {
        name: String,
        #[serde(flatten)]
        point: Point,
    }
    let load = |more| {
        let mut tag = register("i16", more);
        tag["name"] = json!("power");
        serde_json::from_str::<Tag>(&tag.to_string()).map_err(|error| error.to_string())
    };

    let tag = load(json!({"scale": {"factor": 0.5}, "not_available": -32768})).unwrap();
    assert_eq!(tag.name, "power");
    assert_eq!(
        support::read(&tag.point, &[3]),
        Reading::Good(Value::Float(1.5))
    );
    let saved = serde_json::to_string(&tag).unwrap();
    assert_eq!(serde_json::from_str::<Tag>(&saved).unwrap(), tag);

    for (more, reason) in [
        (json!({"scail": {"factor": 0.5}}), "unknown field `scail`"),
        (json!({"scale": {"factr": 0.5}}), "unknown field `factr`"),
        (json!({"mask": 1}), "`mask` does not apply"),
        (json!({"not_available": null}), "null"),
    ] {
        let error = load(more).expect_err(reason);
        assert!(error.contains(reason), "{error}");
    }
}

#[test]
fn refuses_a_list_in_place_of_named_fields() {
    #[track_caller]
    fn no_list<T: DeserializeOwned + std::fmt::Debug>(list: &serde_json::Value) {
        let error = serde_json::from_str::<T>(&list.to_string())
            .expect_err("a list has no names")
            .to_string();
        assert!(error.contains("invalid type: sequence"), "{error}");
    }
    let from_register = json!([
        "multiplier",
        "holding_register",
        1,
        "i16",
        "high_word_first",
        "high_byte_first",
        null
    ]);
    let point = json!([
        "holding_register",
        0,
        "u16",
        null,
        "high_word_first",
        "high_byte_first",
        null,
        null,
        null,
        null
    ]);
    no_list::<Scale>(&json!([100, 0.1, null]));
    no_list::<Plausible>(&json!([0, 1]));
    no_list::<ScaleRegister>(&from_register);
    no_list::<Point>(&point);
    no_list::<PointFields>(&point);
    for field in [
        json!({"scale": [100, 0.1, null]}),
        json!({"plausible": [0, 1]}),
        json!({"scale": {"from_register": from_register}}),
    ] {
        refused(&register("u16", field), "invalid type: sequence");
    }
}
