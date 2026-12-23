//! The saved form of a description.
//!
//! The forms repeat the fields of the public types, and the compiler keeps the two
//! alike. They are separate because the derived reader alone would accept a list in
//! place of named fields, a field without a value, and in a flattened point an
//! unknown name.

use core::marker::PhantomData;

use serde::de::value::MapAccessDeserializer;
use serde::de::{Deserialize, Deserializer, MapAccess, Visitor};
use serde::ser::{Serialize, Serializer};

use rusty_modbus_types::{Address, DataTable};

use crate::number::Number;
use crate::point::{
    ByteOrder, DataType, Plausible, PointFields, Scale, ScaleKind, ScaleRegister, WordOrder,
};

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(remote = "PointFields", deny_unknown_fields)]
struct PointFieldsForm {
    table: DataTable,
    address: Address,
    data_type: DataType,
    #[serde(
        default,
        deserialize_with = "given",
        skip_serializing_if = "Option::is_none"
    )]
    length: Option<u16>,
    #[serde(
        default,
        deserialize_with = "given",
        skip_serializing_if = "Option::is_none"
    )]
    word_order: Option<WordOrder>,
    #[serde(
        default,
        deserialize_with = "given",
        skip_serializing_if = "Option::is_none"
    )]
    byte_order: Option<ByteOrder>,
    #[serde(
        default,
        deserialize_with = "given",
        skip_serializing_if = "Option::is_none"
    )]
    mask: Option<u64>,
    #[serde(
        default,
        deserialize_with = "given",
        skip_serializing_if = "Option::is_none"
    )]
    scale: Option<Scale>,
    #[serde(
        default,
        deserialize_with = "given",
        skip_serializing_if = "Option::is_none"
    )]
    plausible: Option<Plausible>,
    #[serde(
        default,
        deserialize_with = "given",
        skip_serializing_if = "Option::is_none"
    )]
    not_available: Option<Number>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(remote = "Scale", default = "Scale::new", deny_unknown_fields)]
struct ScaleForm {
    factor: f64,
    offset: f64,
    #[serde(deserialize_with = "given", skip_serializing_if = "Option::is_none")]
    from_register: Option<ScaleRegister>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(remote = "ScaleRegister", deny_unknown_fields)]
struct ScaleRegisterForm {
    kind: ScaleKind,
    table: DataTable,
    address: Address,
    data_type: DataType,
    word_order: WordOrder,
    byte_order: ByteOrder,
    #[serde(
        default,
        deserialize_with = "given",
        skip_serializing_if = "Option::is_none"
    )]
    not_available: Option<Number>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(remote = "Plausible", deny_unknown_fields)]
struct PlausibleForm {
    low: Number,
    high: Number,
}

/// Reads an optional field that is there, so it must have a value. `Option` itself
/// would read a null, or an empty key in YAML, as an absent field.
fn given<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    struct Given<T>(PhantomData<T>);

    impl<'de, T: Deserialize<'de>> Visitor<'de> for Given<T> {
        type Value = T;

        fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            f.write_str("a value")
        }

        fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<T, D::Error> {
            T::deserialize(deserializer)
        }
    }

    // Some formats, such as RON, mark an optional value, so ask for one.
    deserializer
        .deserialize_option(Given(PhantomData))
        .map(Some)
}

/// Saves a description as its form, and reads it back from named fields only.
macro_rules! saved_as {
    ($($description:ident as $form:ident),+ $(,)?) => {$(
        impl Serialize for $description {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                $form::serialize(self, serializer)
            }
        }

        impl<'de> Deserialize<'de> for $description {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct NamedFields;

                impl<'de> Visitor<'de> for NamedFields {
                    type Value = $description;

                    fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                        f.write_str("named fields")
                    }

                    fn visit_map<A: MapAccess<'de>>(
                        self,
                        fields: A,
                    ) -> Result<Self::Value, A::Error> {
                        $form::deserialize(MapAccessDeserializer::new(fields))
                    }
                }

                // Asking for a struct would hide unknown names in a flattened point,
                // and asking for a map would read an empty YAML key as an empty map.
                deserializer.deserialize_any(NamedFields)
            }
        }
    )+};
}

saved_as!(
    PointFields as PointFieldsForm,
    Scale as ScaleForm,
    ScaleRegister as ScaleRegisterForm,
    Plausible as PlausibleForm,
);
