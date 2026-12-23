# rusty-modbus-pool

Modbus connection pooling with bounded acquisition, conservative return paths,
passive idle validation, and idle eviction

Pool evidence and recovery gaps are tracked under the
[TCP client](../../docs/conformance/ledger.md#profile-tcp-client) and
[gateway](../../docs/conformance/ledger.md#profile-gateway) profiles.

- 📖 [API documentation](https://docs.rs/rusty-modbus-pool)
- 📦 [Workspace & examples](https://github.com/jscott3201/rusty-modbus)

## Capacity acquisition

`ConnectionPool::get` remains fail-fast: when the relevant non-priority or
per-device priority budget is full and no idle entry can be reused or evicted,
it returns `PoolError::Exhausted`. Call
`ConnectionPool::get_with_acquisition_timeout` to opt into waiting up to one
fixed deadline for that capacity instead.

The acquisition timeout covers only time spent waiting for pool capacity. It
ends once capacity is reserved and does not wrap TCP connection establishment,
transport I/O, or the independent `TcpConfig::connect_timeout`. A zero duration
still performs one immediate idle-reuse or reservation attempt before returning
`PoolError::Timeout` for a full budget.

If a supplied duration is too large to represent as an absolute deadline, the
same initial acquisition attempt still runs. When the relevant budget remains
full after a final state check, the method returns `PoolError::Timeout` instead
of panicking, silently shortening the duration, or treating it as an unlimited
wait. Representable durations retain their requested absolute deadline.

Capacity-change broadcasts are retry hints rather than permits, so waiters may
wake spuriously or because another pool budget changed. Every waiter rechecks
the exact pool state, and no fairness or FIFO order is guaranteed. Cancelling a
capacity wait changes no accounting; cancelling a later pending connection uses
the reservation guard to release its charge. Pool shutdown wakes blocked
waiters, which return `PoolError::ShuttingDown` when shutdown is observed.

`active_count()` reports active accounting charges, including capacity reserved
while a demand or priority-maintenance TCP connector is pending. It does not
report idle connections or expose a separate public pending metric. The
aggregate snapshot described below reports the same active gauge together with
the idle gauge and lifetime lifecycle counters.

## Aggregate lifecycle metrics

`ConnectionPool::metrics()` takes the pool accounting mutex once and copies a
coherent, allocation-free `PoolMetricsSnapshot`. Applications can poll this
dependency-free value and adapt it to their own exporter. It has no labels,
callbacks, observers, registry, per-device dimensions, pending gauge, or
first-party Prometheus/OpenTelemetry coupling.

`active_connections` is the current accounting charge across both pools. It
includes checked-out raw and client leases plus pending demand and priority-
maintenance reservations, so it is not a live-socket count.
`idle_connections` is the number of entries currently retained idle. These
gauges have the same stable-point semantics as `active_count()` and
`idle_count()`.

The three lifetime counters start at zero for each pool, saturate at `u64::MAX`,
never decrease, and remain readable after shutdown while the `ConnectionPool`
value exists:

- `connections_created` counts successful connector results committed as an
  active lease or retained idle entry. Idle reuse does not increment it, nor
  does a successful maintenance connection discarded before commitment because
  shutdown, cooperative stop, or a redundant idle target won.
- `connection_failures` counts demand and priority-maintenance connector futures
  that resolve `Err` after reservation. Capacity exhaustion/timeouts, shutdown
  rejection, operation/probe errors, and connector cancellation do not count.
- `connections_retired` counts committed connections permanently removed from
  the pool lifecycle, without exposing a reason or other dimension.

All counter updates occur under the same `PoolInner` mutex as capacity and idle
state. They are derived from lifecycle transitions rather than tracing events.

## Pool shutdown and bounded quiescence

`ConnectionPool::shutdown()` remains synchronous and nonblocking. It
idempotently seals admission, clears idle connections, wakes capacity waiters,
publishes one sticky cooperative stop to every pool-owned priority-maintenance
task, and hard-aborts the health-check task. It does not hard-abort priority
maintenance. `Drop` calls only this synchronous path, so dropping a pool does not
wait and remains safe without an active runtime.

Await `ConnectionPool::shutdown_and_wait()` inside a live Tokio runtime when the
caller needs proof that those pool-owned tasks have terminated and their
cancellation destructors have run. One lazy detached coordinator hard-aborts and
joins health, joins priority maintenance without aborting it, and publishes
sticky completion. Concurrent callers share that completion, repeated calls
return promptly, and cancelling any public waiter does not detach the handles or
prevent a later caller from observing completion. This also proves cooperative
exit and rollback of any reservation owned by a stopped priority-maintenance
task, whether it is connecting, backing off, or waiting on the standing-policy
fallback. It also includes a blocked pool-owned priority probe: cooperative stop
cancels the read, aborts its client, and then waits without further cancellation
selection for reusable-session shutdown to join the task of the client before
maintenance is considered quiescent.

The wait boundary deliberately excludes caller-owned checked-out raw leases,
reusable client sessions, and pending demand connector futures. Pool-owned probe
sessions are included. The boundary neither waits for excluded work nor proves
that `active_count()` or all pool-accounting references have reached zero.
Runtime teardown can cancel runtime tasks and therefore cannot promise this
asynchronous completion; use the nonblocking `shutdown()`/`Drop` path there.

## Priority warm-up and opt-in replenishment

`PoolConfig::priority_replenishment` is `false` by default. Enabling it maintains
**at least one idle TCP connection** for each distinct configured priority address
whenever that address's per-device capacity and connectivity permit. This is an
idle target, not a fill-to-cap policy, and pre-existing surplus idle entries are
not retired. The configuration truth table is:

| `pre_connect` | `priority_replenishment` | Priority background behavior |
|---|---|---|
| `false` | `false` | No priority background task |
| `true` | `false` | One-time initial warm-up; exits after the target is met or another path prevents reservation |
| `false` | `true` | Standing initial warm-up plus one-idle replenishment |
| `true` | `true` | The same single standing task per distinct address; no duplicate one-shot task |

This table assumes `PriorityDevice::probe` is `None`. A configured probe keeps
the same integrated task alive but does not enable pre-connect or replenishment.

`PoolConfig` is a public struct, so adding this field is source-breaking for a
downstream exhaustive struct literal. Set `priority_replenishment` explicitly or
use `..PoolConfig::default()` when constructing the configuration.

Duplicate `PriorityDevice` addresses start at most one task, and the first
matching entry's `max_connections` and feature-gated probe configuration remain
authoritative. A first cap of zero starts no task, connector, or probe. Before
every TCP attempt, maintenance reserves one charge under the same `PoolInner`
lock and per-device budget used by demand acquisition. It never evicts an active
connection or steals capacity. At the cap with no idle entry, a standing task
waits without running the connector; checkout, retirement, failed demand
establishment, reusable-client completion, passive health retirement, or
shutdown broadcasts a state-change hint for reevaluation.

Connector failure drops the exact reservation, wakes waiters, and then always
observes the configured exponential backoff before retrying. Any successful TCP
establishment resets that backoff, so a later failure starts at the initial delay.
Connection establishment and repeated recovery incur normal network and TCP
handshake costs. A successful connector atomically releases its pending charge
and inserts only when shutdown has not begun and no idle priority entry for the
address already exists. If a reusable client return or another insertion won the
race, the newly connected redundant transport is retired outside the pool lock.

When the target is already met or capacity is unavailable, standing maintenance
waits for either a registered capacity notification or one fresh safety fallback
using `health_check_interval`. Only this replenishment fallback is locally
clamped to a 1ms nonzero floor to avoid spinning; health-task interval behavior is
unchanged. The fallback itself performs no socket write. Unless the separate
active-probe option below is configured, neither it nor an idle entry sends a
request. Neither mechanism proves permanent peer liveness or future protocol
synchronization.

With replenishment disabled, `pre_connect` retains its one-time behavior. It
retries initial connection failures with backoff but exits after one successful
warm-up or when another path makes the one-idle reservation predicate false.
Later checkout or retirement does not restart it. In either mode, a pending
maintenance attempt consumes the per-address budget, so a racing fail-fast `get`
can return `PoolError::Exhausted`.

## Default-off priority active probes (`client` feature)

With the pool's `client` feature enabled, each configured `PriorityDevice` has a
public `probe: Option<PriorityProbeConfig>` field. It is `None` when constructed
with `PriorityDevice::new`, so active probing is always explicit and default-off:

```rust,no_run
use std::time::Duration;
use rusty_modbus_pool::{
    PriorityDevice, PriorityProbeConfig, PriorityProbeOperation,
};
use rusty_modbus_types::{Address, Quantity, UnitId};

# fn configured(addr: std::net::SocketAddr) -> Result<PriorityDevice, Box<dyn std::error::Error>> {
let mut device = PriorityDevice::new(addr, 2);
device.probe = Some(PriorityProbeConfig::new(
    PriorityProbeOperation::ReadHoldingRegisters,
    UnitId(1),
    Address(0),
    Quantity(1),
    Duration::from_secs(30),
    Duration::from_secs(2),
)?);
# Ok(device)
# }
```

Only read-only FC01, FC02, FC03, and FC04 are supported. Construction rejects
broadcast/reserved Unit IDs, function-specific quantities outside `1..=2000`
for FC01/02 or `1..=125` for FC03/04, address spans beyond `0x10000`, and zero
intervals or timeouts. Unit IDs `1..=247` and the direct-TCP ID `0xff` are valid;
address `0xffff` with quantity 1 is valid. Validation errors contain only bounded
operation and numeric/configuration data.

The first attempt is due only after one full interval from maintenance-task
start. Every completed or skipped due attempt schedules one fresh interval from
that completion/skip time, so there is no catch-up burst. Capacity notifications
and replenishment fallback wakes do not postpone an existing deadline. The first
duplicate address owns both cap and probe policy, and a first cap of zero suppresses
all background work. A probe starts the existing one-per-address maintenance task;
it never adds a second task or an in-progress map.

A due attempt can claim only an idle connection for its configured priority
address. Under the pool lock it first performs the same non-consuming passive
inspection used by checkout. Adverse entries retire through the bounded passive
retirement path. One clean entry is removed and transferred from idle to active
accounting atomically, so checkout cannot claim the same transport. The integrated
task serializes this claim with maintenance connectors. Probe-only mode
(`pre_connect=false`, `priority_replenishment=false`) never opens a connection; it
can probe only an idle entry later created and returned by demand. One-shot warm-up
does not become standing replenishment merely because a probe is configured.

Each attempt uses the configured Unit ID and timeout, `max_in_flight = 1`, no
retries, and a client shutdown timeout equal to the probe timeout. It executes
exactly one typed read and discards the values. Any operation error, including a
valid Modbus exception, conservatively aborts and retires the transport. A
successful read still returns the connection only after graceful client shutdown,
an exact local `ReuseEligible` verdict, complete transport recovery, and an atomic
pool-shutdown check. Standing replenishment may replace a retired probe transport;
probe-only and one-shot modes do not silently gain that policy.

These reads have real network, device-processing, and data-table access cost.
Enable them only for explicitly configured TCP priority targets whose selected
addresses are safe to read at the requested cadence. A successful probe means one
validated read plus a local reusable-session verdict. It is not permanent
liveness, proof of future silence, a general protocol-synchronization guarantee,
or a health threshold. Probes never target checked-out sessions and add no
probe-specific metric, gateway, TLS, RTU, Python, CLI, write, or retry behavior.
Their ordinary connection creation and retirement lifecycle effects are included
in the aggregate pool snapshot.

Enabling `client` adds this public field, so downstream client-enabled exhaustive
`PriorityDevice` literals must now specify `probe: None` (or `Some(...)`). Use
`PriorityDevice::new(addr, max_connections)` for source that should compile with
the same constructor across feature sets. Without `client`, the optional client
and types dependencies, probe exports, probe field, and active behavior are
absent; the prior two-field `PriorityDevice` struct shape remains.

Every attempted probe emits one `DEBUG` event under
`rusty_modbus_pool::priority_probe` with message `priority_probe_completed`.
Its bounded fields are `operation`, `probe_result` (`success`, `error`, or
`stopped`), `pool_outcome`, `verdict`, `retirement_reason`, and
`is_priority=true`. It records no socket address, Unit ID, data address, quantity,
response value, payload, credential, or error display text. Passive rejection at
a due instant is a skipped attempt rather than an active attempt; its retirement
uses `rusty_modbus_pool::idle_validation` with trigger `priority_probe`.

This opt-in behavior does not close TCP-013, PR-403, or F-018.

## Passive idle TCP validation

Before checkout charges an idle entry active, the pool passively inspects each
same-address candidate. The periodic health sweep performs the same inspection
for every idle priority and non-priority entry. It performs one non-consuming
`poll_peek` on the socket. Queued input is adverse even when it could decode as a
valid Modbus frame. Peer EOF and a socket error are also adverse. The exact idle connection is retired without consuming or logging its
bytes; checkout continues to another candidate or a normal new reservation.

Priority connections remain protected from age and capacity eviction, but a
priority idle transport with a known adverse signal is retired. Clean/unknown
priority entries remain idle regardless of age. Clean/unknown non-priority
entries remain only until their normal idle timeout or LRU capacity eviction.
Passive retirement preserves the separate priority and non-priority budgets and
wakes capacity waiters when capacity may have become available.

This is an instantaneous observation only: it sends no probe or other socket
write, consumes no receive byte, and never waits for readiness. A no-adverse-
signal result does not prove peer liveness or protocol synchronization. Input can
arrive after validation and before or during the next borrow. In particular, a
late response that is already observable before checkout is retired rather than
handed to the next borrower, but a response racing after validation remains
possible for idle entries created by priority maintenance, verdict-gated client
return, or a successful active probe.
Raw lease drop no longer creates such an idle entry. Across the current
implemented return paths, raw Drop retirement, always-retiring client handoff,
and exact verdict-gated reusable return close F-017's cross-borrower reuse
finding. Passive observation mitigates F-018, but TCP-013 remains a compatibility
deviation: active liveness and protocol proof, the post-observation race, default
recovery policy, gateway composition, exact broader creation-bound evidence, and
benchmarks remain incomplete. Opt-in one-idle replenishment does
not close TCP-013, F-018, or PR-403.

Each passive retirement emits one `DEBUG` event with target
`rusty_modbus_pool::idle_validation` and message
`idle_tcp_connection_passively_retired`. Its bounded fields are `reason`
(`queued_input`, `peer_closed`, `socket_error`, or `other`),
`trigger` (`checkout`, `health_sweep`, or feature-gated `priority_probe`), and
boolean `is_priority`. Addresses, payload bytes, Unit IDs, and error text are not
recorded.

## Raw lease retirement and manual classification

**Compatibility break:** dropping a checked-out raw `PooledConnection` now
always retires its exact TCP transport and releases its active capacity charge.
Raw drop never inserts the connection into idle, even when the lease was never
used or a raw send/receive completed successfully. A later `get` therefore opens
a fresh TCP connection unless an independently created idle entry is available.
Raw callers should expect more TCP handshakes and connection churn.

`PooledConnection::invalidate` remains useful when a caller wants to retire
immediately and classify an observed timeout, cancellation, transport failure,
or protocol ambiguity. The first caller-supplied `LeaseInvalidationReason` is
retained and later invalidation calls and drop are no-ops for accounting.
Ordinary raw drop does not invent an invalidation reason.

Direct callers using a checked-out lease's raw TCP halves can opt into a pure,
conservative suggestion for a `TransportError`. Scope the transport borrow
before deciding whether to invalidate the lease:

```rust
use rusty_modbus_pool::LeaseInvalidationReason;
use rusty_modbus_tcp::transport::TransportSink;

let suggested_reason = {
    let send_result = lease.sink().send(frame).await;
    send_result
        .as_ref()
        .err()
        .and_then(LeaseInvalidationReason::suggested_for_transport_error)
};

if let Some(reason) = suggested_reason {
    lease.invalidate(reason);
}
```

This mechanism and classifier remain manual only. The helper neither invalidates
the lease nor mutates pool state, and a `None` suggestion does not prove health,
reusability, liveness, or protocol stream synchronization. Cancellation may
require an explicit `LeaseInvalidationReason::Cancelled` for classification
because it may not produce a `TransportError`. Raw drop still retires when no
classification is recorded. Neither the helper nor caller classification alone
proves safe reuse; F-017 is closed for current implemented return paths by their
combined retirement and exact return gates. F-018 remains mitigated and TCP-013
remains open for the documented health and recovery gaps.

Each ordinary raw drop retirement emits one `DEBUG` event with target
`rusty_modbus_pool::raw_lease` and message `pooled_raw_connection_retired`. Its
bounded fields are `trigger` (`drop`), `raw_accessed`, and `is_priority`. No
address, payload, Unit ID, invalidation reason, or error text is recorded.

## Retiring high-level client handoff

Enable the opt-in `client` feature to consume a checked-out raw TCP lease as a
high-level client:

```toml
rusty-modbus-pool = { version = "0.2.0", features = ["client"] }
```

```rust,no_run
use rusty_modbus_pool::{ClientConfig, ConnectionPool};

# async fn example(pool: ConnectionPool, addr: std::net::SocketAddr) -> Result<(), Box<dyn std::error::Error>> {
let client = pool
    .get(addr)
    .await?
    .into_retiring_client(ClientConfig::default());
# client.shutdown().await;
# Ok(())
# }
```

`PooledConnection::into_retiring_client` moves the connection and its active capacity
charge into a `ModbusClient`. When the client closes the connection, the capacity is
released exactly once and waiters are notified. That can be earlier than the last handle
of the client goes. The connection always retires, also after a healthy session and
during pool shutdown.

The fence prevents a timed-out, cancelled, or delayed response from one handed-
off session from reaching a later pool borrower on the same TCP connection. It
is one part of the combined current return paths that close F-017's
cross-borrower reuse finding; this method alone does not prove safe reuse,
actively probe liveness, or prove stream synchronization. F-018 remains
mitigated and TCP-013 remains open. Without the `client` feature, the optional
client dependency and both handoff APIs are absent. Raw drop retirement still
applies. This handoff remains available after direct raw-half access because it
can never return idle; prior raw access does not make starting another operation
semantically safe. If the raw halves hold bytes that nobody has taken, the client
starts without a connection. The facade crate's `pool` feature enables the handoffs.

## Verdict-gated reusable client handoff

The same opt-in `client` feature also provides a narrower reusable wrapper:

```rust,no_run
use rusty_modbus_pool::{ClientConfig, ConnectionPool, PooledClientReturnOutcome};

# async fn example(pool: ConnectionPool, addr: std::net::SocketAddr) -> Result<(), Box<dyn std::error::Error>> {
let session = pool
    .get(addr)
    .await?
    .into_reusable_client(ClientConfig::default())?;

let values = session
    .client()
    .read_holding_registers(rusty_modbus_types::UnitId(1), 0, 1)
    .await?;
assert_eq!(values.len(), 1);

match session.shutdown_and_return().await {
    PooledClientReturnOutcome::ReturnedToIdle => {}
    outcome => eprintln!("TCP session retired: {outcome:?}"),
}
# Ok(())
# }
```

`PooledConnection::into_reusable_client` accepts only a pristine lease and keeps
ownership in the pool while exposing borrowed access to the normal high-level
client API. Calling raw `sink()` or `stream()` first permanently disqualifies the
lease and returns `ReusableClientHandoffError::RawTransportAccessed`; the rejected
lease is retired. `addr()` does not disqualify it. An already-retired lease
returns `ReusableClientHandoffError::LeaseUnavailable` rather than panicking.

Only consuming `shutdown_and_return` can reinsert the TCP connection, and only
after graceful shutdown joins the task of the client and the final local
`SessionReuseVerdict` is exactly `ReuseEligible`. Timeout, post-dispatch
cancellation, malformed, mismatched, unknown, duplicate, or typed-invalid
responses, read failure, abort, an incomplete shutdown, wrapper drop, recovery
failure, and pool shutdown all retire the connection and release capacity
without inserting it into idle.

A server on Modbus/TCP may answer a write to unit 0, which this client sends as a
broadcast. That answer is no reason to retire the connection, also if it comes when
the next session has it. Dropping the wrapper ends its client, also if a clone of it
is still held.

This is a local synchronization-safety contract, not a peer-health guarantee. It
assumes a conforming peer does not invent a future duplicate after all valid
requests complete. This handoff alone performs no active probe or quiet-period
test and provides no peer-liveness proof or guarantee of permanent future
silence. A separately configured priority probe has only the bounded meaning
documented above. This opt-in return path does not establish general connection
health. Together with raw Drop and the
always-retiring handoff, its exact verdict and recovery gate closes F-017 for
current implemented return paths. F-018 remains mitigated, and TCP-013 remains
open for the passive-observation race and outstanding liveness, synchronization,
default-policy, gateway-integration, and evidence gaps. The existing
`into_retiring_client` method remains an always-retiring option. For connection
reuse, enable `client`, call `into_reusable_client(...)?` before any raw-half
access, perform operations through `PooledClientSession::client`, then consume
the wrapper with `shutdown_and_return`. Raw drop always retires.

Each `PooledClientSession` lifecycle emits exactly one structured tracing event
with target `rusty_modbus_pool::client_handoff` and message
`pooled_client_session_completed`. Expected outcomes use `DEBUG`;
`transport_recovery_failed` uses `WARN`. It means that the session was clean, but its
client had already been shut down, which closes the connection. For example, an application can
enable these events with an `EnvFilter` directive such as
`rusty_modbus_pool::client_handoff=debug`.

The event fields are bounded labels: `outcome` is `returned_to_idle`, `retired`,
`pool_shutting_down`, or `transport_recovery_failed`; `trigger` is
`shutdown_and_return` or `wrapper_drop`; `verdict` is `reuse_eligible`,
`not_quiescent`, or `retire`; `retirement_reason` is a stable snake-case reason
label (`none` when inapplicable and `other` for a future unknown reason); and
`is_priority` is a boolean. No request, address, Unit ID, error text, or other
high-cardinality value is recorded.

This client-handoff tracing is observability only. Events do not drive or
dimension the aggregate lifecycle counters, add a liveness proof, automatically
invalidate raw leases, or add recovery/backoff policy, and they are not evidence
that any return path is safe by itself. F-017 closure
comes from the combined current return-path behavior; F-018 remains mitigated
and TCP-013 remains open.

## License

Licensed under either the [MIT license](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option. MSRV: Rust 1.100.
