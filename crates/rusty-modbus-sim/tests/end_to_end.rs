//! What a program that collects data does: it reads typed points in groups, with a client that
//! can only read, from two units on one connection.

mod common;

use std::time::Duration;

use common::{ONE, TWO, client_config, exception, timed_out};
use rusty_modbus_client::{ClientConfig, ClientError, ModbusClient, ReadOnlyClient};
use rusty_modbus_registers::{
    ByteOrder, DataType, Point, PointFields, ReadLimits, Reading, Scale, ScaleKind, ScaleRegister,
    Span, Value, WordOrder, group_reads,
};
use rusty_modbus_sim::ModbusSimulator;
use rusty_modbus_types::{Address, DataTable, ExceptionCode, UnitId};
use tokio::time::{Instant, sleep_until};

/// Two power meters behind a gateway. Meter 2 has four faults, one after the other.
const METERS: &str = r#"{
  "units": [
    {
      "id": 1,
      "registers": {
        "holding": [{ "address": 40, "count": 12, "initial": [2300, 0, 0, 0, 15, 0, 0, 0, 0, 0, 1, 2] }],
        "input": [{ "address": 7, "count": 1, "initial": [2] }],
        "coils": [{ "address": 3, "count": 1, "initial": [true] }]
      }
    },
    {
      "id": 2,
      "registers": {
        "holding": [{ "address": 40, "count": 12, "initial": [2250, 0, 0, 0, 65529, 0, 0, 0, 0, 0, 5, 0] }],
        "input": [{ "address": 7, "count": 1, "initial": [1] }]
      },
      "faults": [
        { "type": "silence", "start_ms": 10000, "end_ms": 20000 },
        { "type": "restart", "start_ms": 30000, "end_ms": 32000, "registers": "initial" },
        { "note": "the gateway cannot reach it", "type": "exception", "code": 11, "start_ms": 40000, "end_ms": 50000 },
        { "note": "the gateway has no way to it", "type": "exception", "code": 10, "start_ms": 50000, "end_ms": 60000 }
      ]
    }
  ]
}"#;

const VOLTAGE: u16 = 40;

/// The voltage, the power, the energy, and whether the switch is closed.
fn points() -> [Point; 4] {
    let point = |table, address, data_type, scale| {
        let mut fields = PointFields::new(table, Address(address), data_type);
        if table == DataTable::HoldingRegister {
            fields.word_order = Some(WordOrder::LowWordFirst);
            fields.byte_order = Some(ByteOrder::HighByteFirst);
        }
        fields.scale = scale;
        Point::new(fields).unwrap()
    };
    let mut tenths = Scale::new();
    tenths.factor = 0.1;
    let mut from_register = Scale::new();
    from_register.from_register = Some(ScaleRegister::new(
        ScaleKind::PowerOfTen,
        DataTable::InputRegister,
        Address(7),
        DataType::I16,
        WordOrder::HighWordFirst,
        ByteOrder::HighByteFirst,
    ));
    let holding = DataTable::HoldingRegister;
    [
        point(holding, VOLTAGE, DataType::U16, Some(tenths)),
        point(holding, 44, DataType::I16, Some(from_register)),
        point(holding, 50, DataType::U32, None),
        point(DataTable::Coil, 3, DataType::Bit, None),
    ]
}

/// Finds the part of an answer that has `wanted`.
fn find<V>(answers: &[(Span, Vec<V>)], wanted: Span) -> &[V] {
    let mut parts = answers
        .iter()
        .filter_map(|(read, answer)| read.part(answer, wanted));
    parts.next().unwrap()
}

/// Reads all points of one meter.
async fn read_meter(
    client: &ReadOnlyClient,
    unit: UnitId,
) -> Result<[Reading<'static>; 4], ClientError> {
    let points = points();
    let spans = points
        .iter()
        .flat_map(|point| [Some(point.span()), point.scale_register_span()]);
    let mut wanted: Vec<_> = spans.flatten().map(|span| (span, ())).collect();
    let requests: Vec<_> = group_reads(&mut wanted, ReadLimits::new(8))
        .unwrap()
        .map(|request| request.span)
        .collect();
    assert_eq!(requests.len(), 3, "one for each table: {requests:?}");

    let (mut registers, mut bits) = (Vec::new(), Vec::new());
    for span in requests {
        let (address, count) = (span.address().0, span.count());
        match span.table() {
            DataTable::HoldingRegister => {
                let answer = client.read_holding_registers(unit, address, count).await?;
                registers.push((span, answer));
            }
            DataTable::InputRegister => {
                let answer = client.read_input_registers(unit, address, count).await?;
                registers.push((span, answer));
            }
            DataTable::Coil => bits.push((span, client.read_coils(unit, address, count).await?)),
            table => panic!("no point is in {table:?}"),
        }
    }

    Ok(points.map(|point| match point.span() {
        span if span.table() == DataTable::Coil => point.decode_bit(find(&bits, span)[0]).unwrap(),
        span => {
            let scale = point.scale_register_span();
            let scale = scale.map_or(&[][..], |scale| find(&registers, scale));
            // Only a text needs memory.
            match point
                .decode(find(&registers, span), scale, &mut [])
                .unwrap()
            {
                Reading::Good(Value::Integer(value)) => Reading::Good(Value::Integer(value)),
                Reading::Good(Value::Float(value)) => Reading::Good(Value::Float(value)),
                other => panic!("not a good number: {other:?}"),
            }
        }
    }))
}

fn good(voltage: f64, power: f64, energy: i128, is_closed: bool) -> [Reading<'static>; 4] {
    [
        Value::Float(voltage),
        Value::Float(power),
        Value::Integer(energy),
        Value::Bit(is_closed),
    ]
    .map(Reading::Good)
}

#[tokio::test(start_paused = true)]
async fn one_meter_is_read_on_while_the_other_is_silent_restarts_and_is_out_of_reach() {
    let mut simulator = ModbusSimulator::from_json(METERS).unwrap();
    simulator.start().await.unwrap();
    let start = Instant::now();
    let config = ClientConfig {
        timeout: Duration::from_millis(500),
        ..client_config()
    };
    let connection = simulator.connect_in_memory().unwrap();
    let client = ReadOnlyClient::new(ModbusClient::from_stream(connection, config));

    for second in (1..70).step_by(2) {
        sleep_until(start + Duration::from_secs(second)).await;
        if second == 25 {
            for unit in [ONE, TWO] {
                let unit = simulator.unit(unit).unwrap();
                unit.set_holding_register(VOLTAGE, 2410).unwrap();
            }
        }
        let one = async {
            let one = read_meter(&client, ONE).await;
            (one, start.elapsed())
        };
        let ((one, end_of_one), two) = tokio::join!(one, read_meter(&client, TWO));
        // The clock moves only when everything waits, so this did not wait for meter 2.
        assert_eq!(end_of_one, Duration::from_secs(second));

        let voltage = if second < 25 { 230.0 } else { 241.0 };
        assert_eq!(
            one.unwrap(),
            good(voltage, 1500.0, 0x0002_0001, true),
            "{second} s"
        );
        match second {
            10..20 | 30..32 => assert!(timed_out(two), "{second} s"),
            40..50 => assert_eq!(
                exception(two),
                ExceptionCode::GatewayTargetDeviceFailedToRespond,
                "{second} s"
            ),
            50..60 => assert_eq!(
                exception(two),
                ExceptionCode::GatewayPathUnavailable,
                "{second} s"
            ),
            // The restart brings the voltage from before back.
            _ => {
                let voltage = if (25..30).contains(&second) {
                    241.0
                } else {
                    225.0
                };
                assert_eq!(two.unwrap(), good(voltage, -70.0, 5, false), "{second} s");
            }
        }
        assert!(client.is_connected(), "{second} s");
    }

    client.shutdown().await;
    simulator.stop().await;
}
