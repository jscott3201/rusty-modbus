# ADR 0014: The client core

Status: accepted. Builds on [ADR 0012](0012-protocol-cores-and-rtu-frame-end.md), and amends
it for requests that the caller gives up.

The client matches answers to requests, keeps time limits, and decides what may be sent
again. Today that logic is spread over locks, channels and two tasks. This note says how
it moves into `rusty-modbus-core`, as the module `client`, so that the Tokio client,
the gateway and firmware run the same code.

## Two types

| | Modbus/TCP | RTU |
|---|---|---|
| Requests on their way | Up to N, with a limit from 1 to N set at run time | 1 |
| An answer belongs to | the request with its transaction number | the request on the line |
| Before a request | the caller's pause, if the limit is 1 | the caller's pause, t3.5, and the quiet or turnaround time |

They are two types, so RTU firmware contains no TCP code. The rules for retries, time
limits and answers are shared. The RTU rules are those of ADR 0012. They are in `link.rs`
of `rusty-modbus-rtu` today; they move into the core, and that file goes. The quiet time is
at least t3.5, also if the caller sets a shorter one.

**Input.** The host keeps the receive buffer and passes in all bytes that are not used
yet. The core takes at most one frame in a call and says how many bytes it used. The host
calls again until nothing more is used. An answer borrows from that input, so nothing is
copied. Firmware passes in a whole frame from the timed assembler, or says that one was
discarded. On RTU the core uses no bytes during sending, and the host passes them in again
after it has reported the end.

**Output.** The core writes one frame at a time into a buffer of the host, and the host
reports when the last byte has left, or that sending failed. Two more actions report that
an attempt has ended, also when the caller gave up, and that a request is done.

**Places.** Each request on its way has a place with a copy of its PDU, because a retry
sends it again and some answers repeat it. On a 64-bit machine a place takes about 340
bytes, and a client with 16 of them about 5.6 KB, without the buffers. A place stays taken
during the delay before a retry. If all are taken, `submit` says so; the host has the queue.

On a small chip, the interrupt only puts bytes and their times into a queue, and the main
loop owns the core.

## Time limits

1. **Before sending:** from `submit`, or from the end of the delay before a retry, until
   sending starts. It covers a slow send of another request, the pause, and a busy line.
   Past it, the request ends as "not sent", which includes the "line busy" of ADR 0012. A
   retry that is not sent ends with the error of the attempt before it. If the pause is
   longer than this limit, it counts as the limit.
2. **Sending.** Past it, sending counts as stopped partway. On serial, the host is told to
   stop it.
3. **The answer:** the timeout of the request, from the end of sending. It can be set for
   each request.

Each retry has these limits again. An answer that the host already holds wins over a
deadline, because it passes in its bytes first.

**Every error says whether sending had begun** in any attempt. If it had, a write may have
reached the device.

## What may be sent again

| What happened | Read | Write |
|---|---|---|
| Exception 06, device busy | Yes | Yes: the specification says to send it again later (V1.1b3, §7) |
| No answer in time | Yes | No |
| On serial: wrong CRC, or no length can be found | Yes | No |
| Anything else, exception 05 included | No | No |

Reads are 01 to 04, 07, 0B, 0C, 11, 14, 18 and 2B/0E. All else is a write, 08 and 17
included. The caller can forbid repeats for any request, for example for a FIFO that a read
drains, and can allow them for a custom function. A request that allows them for a standard
write is refused. A repeat on Modbus/TCP has a new transaction number. After a close
nothing is sent again, and the caller gets the error that led to it.

## Answers

The core has the check of ADR 0012 for RTU. Modbus/TCP uses the same one. Unused bits that
are set in a bit read fail the request, as today, but are no fault of the line.

**The caller gives up.** Before sending, or during the delay before a retry, the request is
removed. During sending, the frame is finished. After that its place is free, and its answer
is dropped when it comes. On RTU the line stays taken until then, or until the timeout and
the quiet time are over. The core keeps the unit, the function and the length that the
answer must have. Any other frame from that unit is a fault of the line. On RTU-over-TCP, a
new request before that closes the connection.

## Faults on Modbus/TCP

| What happened | The request | Then the connection |
|---|---|---|
| Unknown transaction number: late, or a second answer | – | Goes on; the answer is dropped and counted |
| Known number, but it does not answer the request | Fails | Goes on |
| No answer in time | Fails, or is sent again | Goes on |
| Sending fails or stops partway | Fails | Closes |
| A header that cannot be right | All fail | Closes |
| The connection ends | All fail | Closed |

After any close, a request that was never started ends with the reason for the close, and
with 0 attempts.

**Sending that stops partway** closes, because the rest of the frame would otherwise go out
with the next request, after the caller was told that this one failed. The host drops the
stream and does not shut it down in order, which could still send what TLS holds. It ends a
stream in order only after a shutdown that let every request finish. Over TLS the peer then gets
`close_notify` (RFC 8446, section 6.1).

**A write without an answer** must not leave after the close either. An operating system goes on
sending what it has taken, also after an ordinary close and after the end of the process. So a host
on TCP tells the socket to drop its unsent bytes on close (`SO_LINGER` with 0) before it hands a
write over, and takes that back once an answer to this or a later request has come. A reset can get
lost, and the device then keeps a dead connection, so all other closes stay in order.
`Request::is_read` tells which requests need it.

**Strict mode** closes on every row except the first.

**Transaction numbers** run from 1 to 65,535, and one that is still in use is skipped,
whatever places are free. An answer that is 65,535 requests late can still match. Today
that can happen after about 4,000, if all other places are taken.

All requests that get no answer have number 0, and no other request has it. These are
broadcasts and 08/0004. A device that takes unit 0 for itself answers a broadcast all the
same, and that answer can come late, when a pool has given the connection to another client.
The numbers of that client start at 1 again, so with a number from the count the answer could
pass for one to its own request. With number 0 and unit 0 it matches none, and the host does
not take it for a sign that the connection is out of step.

**Unit 0** is a broadcast by default. Only 05, 06, 0F, 10, 15, 16 and 08 can be broadcast,
and they are done once they are sent; anything else is refused. The caller can say that the
peer is the device itself. Then unit 0 is an ordinary unit (messaging guide V1.0b,
§4.4.1.2).

## Behaviour that changes

- A send that fails or takes too long closes the connection. Today the client goes on, and
  sends a read again.
- The timeout starts when sending ends, so a call can take longer than now.
- A request that waits too long for its turn ends as "not sent" and is not sent again. Now
  it is a timeout, and a read is sent again.
- A frame whose caller gives up during sending is finished. Now its rest goes out with the
  next request, or never.
- An answer that came before the deadline counts, also if the client looks at it later.
- An answer that comes before the host reports the end of sending counts. Today a failed
  send wins over it.
- A read is sent again after a wrong CRC on serial.
- On Modbus/TCP, answers to 14, 15 and 2B are checked more strictly.
- 15 can be broadcast.
- With retries off, the caller gets the plain error and not `RetriesExhausted`.

Errors keep the expected and the received value of an answer that does not fit.

## What stays in the host

Sockets and ports, tasks, waiting callers, the queue, shutdown, logs, and the verdict on
whether a pool may use a connection again. The end of each attempt is reported with the
request, transaction number, attempt, times and result, so the host can build that
verdict and an outcome hook from it.

## Left open

The Tokio client's public names, and which settings belong to a client and which to one
request. The pull request that moves it decides them.
