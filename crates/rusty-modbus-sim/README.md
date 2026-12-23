# rusty-modbus-sim

A Modbus/TCP device to test clients against, as a library and as a program. It has one or
more units behind one address. Each unit has its own registers, and can misbehave: it is
silent or slow, refuses requests, changes its word order, or restarts. A test controls
this while it runs, and a JSON file says when it happens for the program.

The [simulator profile](../../docs/conformance/ledger.md#profile-simulator) uses
the existing [TCP server](../../docs/conformance/ledger.md#profile-tcp-server).
The ledger records repository evidence and open profile gaps for both.

## In a test

```rust
use std::time::Duration;

use rusty_modbus_sim::{Fault, ModbusSimulator, SimConfig, generic_io, power_meter};
use rusty_modbus_types::UnitId;

async fn a_slow_meter() -> Result<(), Box<dyn std::error::Error>> {
    let config = SimConfig::device(generic_io(UnitId(1))).with(power_meter(UnitId(2)));
    let mut simulator = ModbusSimulator::from_config(config)?;
    let address = simulator.start().await?;
    println!("connect a client to {address}");

    let meter = simulator.unit(UnitId(2))?;
    meter.set_input_register(0, 2310)?;
    let slow = meter.add_fault(Fault::delay(Duration::from_millis(300)))?;
    // The next request to unit 2 gets its answer after 300 ms.
    meter.remove_fault(slow);
    simulator.stop().await;
    Ok(())
}
```

A change counts from the next request on, also on a connection that is open already. A
request that the unit has started on ends as it began. Only a restart loses the answers that
a delay still holds back.

`set_holding_registers` and `set_input_registers` set several registers in one step. Use them
for a value that has more than one. With one call for each register, a request can come in
between and read half of the new value.

`hvac_controller`, `power_meter`, `vfd_drive` and `generic_io` make ready-made units, and
`UnitConfig::new` makes one in which every register is 0. A device can have several of a
kind.

All times follow the Tokio clock, so a test can pause it and never waits for real. Such a
test connects with `ModbusSimulator::connect_in_memory`, which returns the client's end of
the connection as a byte stream. A paused clock moves on whenever the runtime is idle. It
does not know of bytes on their way through a socket, so over TCP the time limit of a client
can run out for no reason.

## Controls

| Control | `type` in JSON | In Rust | What a client sees | With a trigger |
|---|---|---|---|---|
| Silence | `silence` | `Fault::silence` | No answer, also not later. The connection stays open, and other units on it go on. | yes |
| Delay | `delay` | `Fault::delay`, `Fault::random_delay` | The answer comes late. | yes |
| Exception | `exception` | `Fault::exception` | This exception. The request does not run. | yes |
| Word order | `word_order` | `Fault::word_order`, `Fault::word_and_byte_order` | The words of each value in the opposite order. | no |
| Restart of a unit | `restart` | `SimulatedUnit::restart`, `Fault::restart` | No answer for a time, also not to requests from before. Then the unit is back, with its registers as they were or with their initial values. | no |
| Restart of the device | an entry in `restarts` | `ModbusSimulator::restart` | All connections close at once, and new ones are refused for a time. | no |

In JSON, all but the last are entries in the `faults` of a unit. In Rust, `add_fault` takes
them while the simulator runs. Each can have `start_ms` and `end_ms`, counted from the start
of the simulator. Without them it acts all the time. The end no longer belongs to it.

**None of them is a device that has lost its power or its cable.** Such a device closes
nothing. Its clients wait for an answer until their own time limit, and a connect gets none
either. The nearest is a silence of every unit, with `unserved` at `ignore`. New connections
still succeed then. A restart of the device is far from it: the client sees at once that its
connection closes, as when the program in a device starts again.

**Silence.** Drops every request, also one that a unit answers without its registers, such
as Read Device Identification. A TCP connection on which no request arrives for 30 seconds
closes, as always.

```json
{ "type": "silence", "start_ms": 10000, "end_ms": 15000 }
```

**Delay.** Fixed, or a random number of whole milliseconds from `delay_ms` to
`max_delay_ms`. The same `seed` gives the same delays in every run. The request runs when it
arrives, and the delay holds only its answer back.

The simulator runs the requests of one connection one after the other. **So a slow unit also
holds up the other units on that connection.** Other connections go on, also with requests to
the slow unit. A gateway with one serial line is worse: there, a slow device holds up all
connections. To see that, a test sends everything on one connection.

```json
{ "type": "delay", "delay_ms": 20, "max_delay_ms": 80, "seed": 1 }
```

**Exception.** Any `code` from 0 to 255.

```json
{ "type": "exception", "code": 6 }
```

**Trigger.** Silence, a delay and an exception can be for some requests only: those with a
`function` code, those that touch an `address`, or both. The address can be anywhere in the
range of the request, and for 0x17 in either range. A request with a wrong count touches no
address. Without a `trigger`, a fault is for every request.

```json
{ "type": "exception", "code": 2, "trigger": { "function": 3, "address": 100 } }
```

**Word order.** The register blocks say where a unit has values of 2 or 4 registers. This
one has two values, at addresses 0 and 2:

```json
{ "address": 0, "count": 4, "values": [{ "address": 0, "registers": 2, "count": 2 }] }
```

The control rearranges the registers of all these values, and no request sees half of it. So
clients read and write them as before. `swap_bytes` also changes the bytes in each register.
When the control ends, the registers change back.

```json
{ "type": "word_order", "swap_bytes": true, "start_ms": 20000 }
```

**Restart of a unit.** `registers` is `keep`, the default, or `initial`. The unit then has
its other faults and its word order again, and initial values come back in that order. The
restart loses the answers that a delay still holds back, as a real device does. The requests
behind them on the connection wait as long as before.

```json
{ "type": "restart", "start_ms": 30000, "end_ms": 32000, "registers": "initial" }
```

**Restart of the device.** An entry in `restarts`, at the top of the file. It takes the same
`registers`, for all units.

```json
{ "start_ms": 60000, "end_ms": 65000 }
```

The device comes back on the same port, because the simulator never gives it up. No other
process can take it in between. The operating system therefore still accepts a new TCP
connection in that time, and the simulator closes it at once. A client's connect succeeds,
and its first request fails. `connect_in_memory` returns an error.

## Configuration

[`examples/basic.json`](examples/basic.json) is one static unit, and
[`examples/faults.json`](examples/faults.json) has two units with faults.

| Field | Default | Meaning |
|---|---|---|
| `listen_addr` | `127.0.0.1:0` | IP address and port. Port 0 takes a free one. |
| `device` | none | The id of the unit that is the device itself. It also answers ids 0 and 255. |
| `unserved` | `ignore` | What a request for an unknown unit gets: `ignore` is no answer, `path_unavailable` is exception 0A, and `target_failed_to_respond` is exception 0B. |
| `units` | required | The units. |
| `restarts` | none | The restarts of the device. |

| Field of a unit | Default | Meaning |
|---|---|---|
| `id` | required | 1 to 247, or 255. |
| `vendor_name`, `product_code`, `revision` | those of the simulator | The answer to Read Device Identification. Each has up to 244 bytes, which is what fits. |
| `registers` | all 0 | Lists of blocks: `holding`, `input`, `coils`, `discrete_inputs`. A block has an `address`, a `count` and `initial` values. All other addresses exist too, and hold 0. |
| `faults` | none | The controls above. |

JSON has no comments. Units, blocks, `values`, faults and restarts can have a `note`, which
the simulator ignores.

The simulator refuses a file that contradicts itself, and names the place, such as
`units[0].faults[1]`. The same rules hold for changes at run time.

- Unknown and double fields are errors at every level. The message has the line and the
  column.
- Two faults cannot want something else for the same request at the same time, such as a
  silence and an exception. A delay goes with both. Two restarts cannot overlap.
- An end comes after its start, and a restart has an end.
- A trigger has a function, an address or both. It can match a request, so its function has
  an address if the trigger has one.
- Blocks of one table do not overlap, fit in the 65536 addresses, and have no more initial
  values than their `count`. The same holds for `values` in their block.
- Registers do not change by themselves yet. The `mode` of a block is `static`, `min` is 0
  and `max` is 65535. These are the defaults, and nothing else is accepted.

## As a program

From a workspace checkout:

```bash
cargo run -p rusty-modbus-sim -- crates/rusty-modbus-sim/examples/basic.json
```

From crates.io:

```bash
cargo install rusty-modbus-sim
rusty-modbus-sim device.json
```

The only arguments are one configuration path and `-h`/`--help`.

When the simulator listens, it writes one line to stdout and flushes it:

```text
RUSTY_MODBUS_SIM_READY address=<SocketAddr> units=<id>[,<id>...]
```

These are always three fields in this order, with one space between them. `address` is
Rust's form of a `SocketAddr`, so an IPv6 address has brackets, and the port is the real one
if the file says 0. `units` has the ids of all units as decimal numbers, from the lowest to
the highest, with commas and no spaces.

On Unix, SIGINT or SIGTERM stops the simulator. Other platforms use Ctrl-C. It then waits a
limited time for the requests that are running, and writes:

```text
RUSTY_MODBUS_SIM_STOPPED
```

Diagnostics go to stderr. If the configuration is wrong or the address is taken, there is no
line on stdout, and the exit code is 1.

## License

Licensed under either the [MIT license](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option. MSRV: Rust 1.100.
