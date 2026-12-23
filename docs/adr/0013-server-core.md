# ADR 0013: The server core

Status: accepted. [ADR 0003](0003-atomic-compound-data-store-operations.md) stays in force,
except that 0x17 returns no count.

The server's request handling is asynchronous, allocates a `Vec` for each answer, and
asks a store with more than 30 methods. Firmware can use none of it. This note says how
the handling moves into `rusty-modbus-core`, as the module `server`, and what changes
for a store. The module keeps no state and no time, so rules 2 to 4 of
[ADR 0012](0012-protocol-cores-and-rtu-frame-end.md) have nothing to govern in it. The
others apply.

## Three steps

1. **Check.** `server::accept` takes a request PDU and returns a checked request, or
   writes the exception, unless the request is a broadcast. It uses the decoders of
   `rusty-modbus-codec`, and makes every check that needs no data.
2. **Access.** The checked request says what to read or write, one access after the
   other. Most requests have one; a file request (0x14, 0x15) has one for each group.
   The host asks its store, with or without an `await`.
3. **Answer.** A read goes straight to its place in the caller's buffer. The answer to a
   write repeats fields of the request.

`server::serve` does all three for a synchronous store. It takes the store, the PDU, the
unit id, whether the request is a broadcast, the device identification and the buffer.
It returns the length of the answer, with the exception code if it is one, or that no
answer is due. The Tokio server takes the same steps and awaits in the second, so the
checks and the answers exist once.

On serial, the PDU is written at its place in the frame, and a new call adds the unit id
and the CRC around it. A small chip then needs one buffer for the answer and not two.

## The stores

| | Synchronous, in the core | Asynchronous, in `rusty-modbus-server` |
|---|---|---|
| Called with | `&mut self` | `&self`, so connections run at the same time |
| For | Firmware, and simple stores | `InMemoryStore`, Python, slow devices |

Both have the same shape:

- **Four methods for data:** read bits, read registers, write bits, write registers.
  Each gets the first address and a view of the values in wire order. A read also gets
  the table: coils or discrete inputs, holding or input registers. A write needs none,
  because only coils and holding registers can be written. The four methods replace the
  separate ones for each table, for one or many values, and for packed or unpacked ones.
- **A view has the length of the request,** so a store returns no count and cannot
  return a wrong one. The core sets the space for an answer to zero first, so a store
  that fills in too little does not send bytes of an earlier answer.
- **A write checks its whole range before it changes anything.**
- **0x16 and 0x17 stay methods of their own,** answer 01 unless the store has them, and
  are not built from reads and writes. Another connection, task or interrupt could change
  the data in between, also with `&mut self`, if the store shares its data. This is the
  rule of ADR 0003.
- **Every other function is optional** and answers 01 unless the store has it: 0x07,
  0x0B, 0x0C, 0x11, 0x14, 0x15, 0x18 and custom functions. Each gets the space that its
  answer can have. If it returns a length that does not fit, the answer is 04. A FIFO
  with more than 31 registers is 03, as the specification says (V1.1b3, §6.18).
- **For 0x08,** the core answers sub-function 0x0000 unless the store does. The others go
  to the store, which may also say that no answer is due. Data that the store returns has
  one word (V1.1b3, §6.8.1), or any number of them for 0x0000. Otherwise the answer is 04.
- **Device identification** is borrowed text from the host. Without it, 0x2B/0x0E
  answers 01.

A wrapper with one lock lets the Tokio server use a synchronous store. Its requests then
run one at a time.

## Exception codes

A request that breaks several rules gets the first of these:

1. 01 for a function, a 0x08 sub-function or a 0x2B type that the core does not know
2. 03 for a length, a count or a value
3. 02 for an address range past 0xFFFF
4. What the store returns, which includes 01 for a function that it does not have

File requests differ. Groups are checked in turn, each for its reference type and record
range (02), then its data length (03). The size of a file read's answer comes last (03).
All of this comes before the first access.

## Unit identifiers

The host decides what a unit id means, and tells the core whether the request is a
broadcast. The core passes the unit id on to custom functions and does not interpret it.

| Unit id | Serial | TCP and TLS |
|---|---|---|
| One that the host serves | Run and answer | Run and answer |
| 0 | Broadcast: run writes, answer nothing | The device itself: run and answer (messaging guide V1.0b, §4.4.1.2) |
| 255 | Not for this server | The device itself |
| Any other | Silence | Silence, unless the host chooses otherwise |

On TCP, the host names one of its units as the device itself, or none. With none, 0 and
255 are like any other. On serial, only units 1 to 247 can be served. A gateway has its
own rules and is not covered here.

On a broadcast, 05, 06, 0F, 10, 15, 16 and 08 run. 17 does not, because it reads. This
is as today.

## Behaviour that changes

- A TCP request to unit 0 is run and answered. Today a read is dropped, and a write runs
  without an answer.
- The client treats unit 0 as a broadcast. In the same release, a TCP or TLS client can
  be told that its peer is the device itself, and then waits for the answer. The default
  stays broadcast, because a gateway does not answer.
- An unknown type under 0x2B gives 01, as type 0x0D does today. It gives 03 now.
- A PDU over 253 bytes gives 01 if its function, 0x08 sub-function or 0x2B type is
  unknown. It gives 03 now. The framing never delivers such a PDU.
- A 0x08 request for another sub-function than 0x0000 needs exactly 2 data bytes
  (V1.1b3, §6.8.1), and otherwise gives 03. Today any even number goes to the store,
  also 0. The value of the two bytes is still for the store to check. The data of the
  answer follows the same rule, with 04.
- 0x18 gives 01 if the store has no FIFO. It gives 02 now.
- One group of a file read may have 124 registers, which is what fits in an answer. The
  limit is 122 now. A request over the limit gives 03, for one group (02 now) and for all
  together, before the store is asked.
- A file read checks the size of its answer before the first access. Today it does so
  between reads.
- A store sees no difference between a 05 and a 0F for one coil, or a 06 and a 10 for one
  register. The Python store calls its method for a single value when there is one value.
- A store that fills in too few values sends zeros for the rest. One that returned too
  small a count gave 04. The Python store still gives 04 for a list of the wrong length.
- A store can no longer cause a panic by shortening the buffer that it is given.

## Left open

- Counters, the event log and listen-only mode of a serial server. They come with the
  hosted RTU server, the first to need them.
- The names in the asynchronous trait. The pull request that moves the Tokio server onto
  the core decides them.
