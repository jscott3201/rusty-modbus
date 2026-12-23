# ADR 0012: Protocol cores, and finding the end of an RTU frame

Status: accepted. Replaces ADR 0001. Amends ADR 0002 and ADR 0004. Amended by
[ADR 0014](0014-client-core.md) for requests that the caller gives up.

`rusty-modbus-core` will hold the framing, client and server logic as state
machines that do no I/O. The Tokio crates and firmware both drive the same code.
This note gives the rules for that crate, and says how each kind of host decides
where an RTU frame ends.

## Rules for a core

1. **One `no_std` crate, no allocator, no `std` feature.** It has a module for
   each role. It builds for Cortex-M0+, so it uses no compare-and-swap.
2. **Time is an argument.** Calls take `now`, a monotonic time in nanoseconds. A
   `now` earlier than the last one counts as the last one. `next_deadline()` says
   when to call `on_deadline(now)`, which changes nothing if nothing is due. The host
   passes in the bytes it already holds before it makes that call.
3. **Input cannot fail.** Bytes and deadlines go in through calls that return no
   error. Bad input is counted and dropped. Constructors and the host's own
   requests can return errors.
4. **Effects are pulled.** After each call the host runs `poll_action()` until it
   returns `Idle`. That enum is exhaustive, so a new action cannot be missed. The
   host reports back when a frame has been sent.
5. **The caller owns the buffers and tables.** Frames are borrowed. Sizes are const
   generics.
6. **Errors are small `Copy` enums** and `#[non_exhaustive]`.
7. **No clock, lock, task, log call, random source or TLS.** Counters are `u32`
   values that the host takes and adds up.
8. **No text formatting and no 64-bit division while handling a frame.** Both cost
   a small chip flash and time.
9. **Tests pass each `now` by hand**, with no runtime.
10. **One copy.** Framing code moves as it is and is reshaped to these rules
    afterwards. The client logic uses locks and channels, so it is rewritten and
    tested against the old behaviour. The old copy goes in the same series of pull
    requests.

## The end of an RTU frame

RTU marks the end of a frame with silence. Only a host that sees when each byte
arrives can measure that.

| Host | How it finds the end |
|---|---|
| Firmware, client or server | The timed assembler, with arrival times from the UART |
| Client on a hosted serial port | The expected length, then the CRC |
| Client over RTU-over-TCP | The same |
| Server on a hosted serial port | Not decided here; see the last section |

An operating system delivers bytes in groups, so gaps between reads say nothing
about gaps on the wire. A hosted port therefore never splits or rejects a frame
because of timing.

**Expected length.** A frame with the exception bit set has 5 bytes. Otherwise the
length is fixed by the function, given by a count in the frame, or, for an echo,
equal to the request. The request is used only for a frame with its unit and
function. A custom function, or an FC 0x2B type other than 0x0E, must state its
length rule with the request, or the request is refused before it is sent.

The CRC is checked once, at that length. Nothing scans for a length at which the
CRC happens to match.

## What the client does with it

The same rules hold for firmware, where a frame that the assembler discards counts
as a wrong CRC.

| What happened | Result | Then, on serial | Then, on RTU-over-TCP |
|---|---|---|---|
| Good frame that answers the request | Deliver it | Go on | Go on |
| Good frame from another unit | Drop it and keep waiting; the timeout keeps running (serial guide V1.02, §2.4.1) | Go on | Go on |
| Good frame from the right unit that does not answer the request | Fail | Wait for quiet | Close |
| Wrong CRC, no length can be found, or a length over 256 bytes | Fail | Wait for quiet | Close |
| No answer before the timeout | Fail | Wait for quiet | Close |
| The caller gives up after sending began, or sending stops partway | Fail | Wait for quiet | Close |
| Bytes with no request pending | Drop them | Wait for quiet | Close |

**An answer** has the request's unit, and its function with or without the exception
bit. It decodes, unless it only repeats the request, and it matches all that the
request fixes: the count of a read, the echoed fields of a write, the sub-function or
FC 0x2B type. The core checks this, so every host gets the check.

**No answer is due** to a broadcast, or to FC 0x08 sub-function 0x0004. They succeed
once sent. The next request then waits for a turnaround time, set per line.

**A request is pending** from the moment its sending starts. The host passes in the
bytes it already holds before that. A request given up earlier is just removed.

The hosted transports do not see a caller give up. There a request stays pending until
its answer has come or its timeout has ended. If the whole answer still comes in that
time, the line is free. A new request before that waits on serial, and closes the
connection on RTU-over-TCP.

**The timeout** starts when sending ends. It must allow for the longest answer at the
line's speed. Sending has a time limit of its own; past it, sending counts as stopped
partway. A failed write may still have reached the device, so it is never sent again.

**Waiting for quiet** means that the reader keeps running and drops what arrives,
including bytes it already holds. No request is sent until the line has been silent
for a set time. The silence counts from the last byte, or from the end of the failed
request's timeout if that is later, because the real answer can still come until then.
A bad frame therefore costs as much time as a lost one.

The quiet time is set per line, has a documented default, and must be longer than the
port takes to deliver bytes. A request waits for the line no longer than its own
timeout plus the quiet time, or than the turnaround time if that is longer. It then
fails as "line busy" without being sent, and that failure does not restart the count.

**Closing** is final. Every later request, and every retry, fails at once as "not
connected", and the caller opens a new client. If a retry fails like this after a
timeout, the caller gets the timeout.

Four limits remain, and the documentation says so. RTU has no request number, so an
answer that comes after the quiet time can still be taken for the next one. So can an
answer that reaches a new connection, or a port that was opened again, and the second copy
from a device that answers twice, if the line was silent between the two. And a port that
returns the client's own bytes makes some writes look answered.

## What this changes

**ADR 0001 is replaced.** There is one way to open a serial port, and it takes a
validated configuration. The baud rate and character format have no default. The
formats are 8E1, 8O1 and 8N2, plus 8N1, which is not in the serial guide but which
many devices use. Timers follow the real character length, 10 bits for 8N1 and 11
for the others. These rules of ADR 0001 stay:

- t1.5 and t3.5 are each computed from the baud rate and rounded up. Above 19,200
  bit/s they are 750 microseconds and 1.75 milliseconds.
- On a serial port a client sends to units 0 to 247 only. An answer from 0, or from
  248 to 255, counts as one from another unit.
- `rtu` does not need `tokio-serial`; `rtu-serial` adds it.

A request goes out only after t3.5 of silence since the last byte sent **or
received**. Today only the last byte sent counts.

**ADR 0002 is amended.** The t1.5, t3.5 and quarantine rules of the assembler stay,
and move into the core. Its errors, deadline tokens and `Duration` arithmetic give
way to rules 2, 3, 7 and 8. Its users are firmware, not hosted ports.

**ADR 0004 is amended.** `CrcScanCompatibility` and the policy setting are removed.
The length rules of `FunctionAwareStrict` become the only ones, and the pending
request adds the FC 0x08 echo and custom functions. A gateway route that forwards
custom functions must state their length rules.

## Left open

A server on a shared hosted line also hears requests and answers meant for others,
and must follow them by length alone. That is unproven. The item that builds the
hosted RTU server decides it, and may limit such a server to a line of its own.
