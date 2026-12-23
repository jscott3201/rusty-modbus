# Codec, frame, RTU assembler, server core, and client core fuzzing

This directory is an isolated Cargo workspace for bounded parser and event targets.
Its lockfile and target directory are separate from the repository workspace;
`rusty-modbus-codec` remains a no-default-features dependency. The `frame`
feature selects codec targets that use `rusty-modbus-frame`; the `assembler`,
`server` and `client` features select the RTU timing target, the server target and the
client target, which need `rusty-modbus-core` only.

## Toolchain

The checked-in pins are:

- `nightly-2026-09-26`, with `rust-src` and `rustfmt`;
- `cargo-fuzz 0.13.2`;
- the dependency versions in `fuzz/Cargo.lock`.

Install the tools without replacing the repository's stable 1.100.1 toolchain:

```console
rustup toolchain install nightly-2026-09-26 --profile minimal \
  --component rust-src --component rustfmt
cargo install cargo-fuzz --version 0.13.2 --locked
```

`python3 scripts/fuzz.py check` verifies those pins, the isolated locked Cargo
metadata, and every retained corpus hash before a run.

## Target contracts

| Target | Boundary | Contract |
|---|---|---|
| `pdu_decode` | `decode_pdu_ref`, `decode_request`, `decode_response` | Calls all public dispatchers on at most 254 bytes. Empty, malformed, unknown, and oversized inputs are expected errors. File Record and Device Identification are reached through retained inputs. |
| `mbap_stream` | `MbapCodec::decode` | Appends bounded chunks, drops each decoded frame, and requires every emitted frame to reduce the retained buffer. A decoder error ends that input. Decoded frames are encoded and decoded once for consistency. |
| `rtu_assembler` | `Assembler` byte and deadline calls | Runs at most 512 four-byte events with explicit timestamps. It covers exact t1.5/t3.5 boundaries, quarantine, old and early timers, earlier timestamps, saturation, whole-candidate CRC, and fixed ADU bounds. Each frame must be the bytes passed in since the last boundary, with a valid CRC, and the counters must match the events. |
| `rtu_frame` | `RtuCodec::decode` | Treats at most 257 bytes as one complete candidate ADU. It checks CRC/frame behavior only; it does not model serial reads, t1.5, or t3.5. |
| `rtu_tcp_stream` | `RtuOverTcpCodec::decode`, `rtu::decode_response` | Uses the incremental bounds from `mbap_stream` for request and response framing. It also runs `request_length` and `response_length` on every prefix, with and without a pending request: a known length must not change, and 256 bytes must always give a length or an error. With a pending request it decodes an answer one byte at a time, with a right and a wrong CRC, and checks that a request that may be sent has an answer with a length. |
| `server_request` | `server::serve`, `server::accept` | Runs one request PDU of at most 254 bytes against a store that fills its space, leaves it empty, fails at a chosen call, or returns any length. Each call must be inside the limits of the protocol, and a broadcast must not read. The answer has 1 to 253 bytes, does not depend on what was in the buffer, and passes `PendingRequest::check_answer`, or is the exception code alone. A refused request must not reach the store, and a broadcast gets no answer. |
| `client_input` | `TcpClient::on_bytes`, `RtuClient::on_bytes`, `RtuClient::on_frame` | Sends requests at time zero, one of them from the input, and passes the rest of the input in as received bytes, or as one frame from the timed assembler. An answer must be no exception, pass `check_answer` and come from the right unit, on TCP with the right transaction number. What counts as an exception must be a function code and an exception code. Each accepted request must have one result, `Ok` only with an answer or if none is due, and less than one frame may stay in the buffer. Then all deadlines run out, and each must be later than the one before. The input runs a second time in larger groups and must lead to the same result. |

The two stream targets interpret their input prefix as a chunk schedule. The
first byte selects one through sixteen schedule bytes. Each schedule byte maps
to an append width of one through 64 bytes; the remaining bytes are the stream.
Target input is capped at 2,048 bytes. After `Ok(None)` the target waits for the
next append, and after `Err` it discards the decoder.

The assembler target uses a ten-byte header for validated nanosecond timing and
an initial epoch, followed by four-byte operations. Timestamp modes select exact
boundaries, nearby values, regressions, and values near `u64::MAX`; deadline
operations aim at the active deadline or at one that has moved since. The harness
keeps only one old deadline and caps processing at 512 events.

The server target reads two bytes before the PDU: the destination and what the store
does, and a parameter that is also the unit identifier.

The client target takes its settings, the width of a group of bytes and the length of
one PDU from the first three bytes. The PDU and the received bytes follow.

These harnesses bound input copies, decoder calls per append, retained buffers,
and encoded round-trip buffers. They do not retain decoded frame sequences.

## Replay and campaigns

Replay always passes a sorted, nonempty list of individual retained files to
libFuzzer. It never passes a corpus directory. Each file runs once in
libFuzzer's default single process with the recorded target seed, a two-second
per-input timeout, a 2 GiB RSS limit, a 2,048-byte input limit, and final
statistics:

```console
python3 scripts/fuzz.py replay
python3 scripts/fuzz.py replay pdu_decode mbap_stream
```

A campaign accepts one target, positive duration, and explicit seed. Scheduled
CI derives a nonzero 32-bit seed from the workflow run ID and a target-specific
offset, then records it in the run metadata. The script copies the target's
retained inputs into a temporary corpus, so libFuzzer does not add files to the
reviewed corpus:

```console
python3 scripts/fuzz.py campaign rtu_assembler \
  --seconds 60 --seed 3230003003
```

Generated logs, metadata, and crash artifacts are written below
`fuzz/artifacts/` unless `--output` selects another directory. Metadata records
the commit, command, pins, seed, requirement-ID union, and artifact paths.
An output path must be new or carry the ownership marker from an earlier run;
the tool rejects unmarked directories, symlinks, and protected repository paths.
The final temporary campaign corpus is copied to `generated-corpus/` in that
output for optional manual review; the committed corpus is not changed.
After a failed run the script attempts a bounded `cargo fuzz tmin` for each new
artifact. A minimization error is recorded but does not replace the original
failure status.

## Retained corpus changes

`fuzz/corpus/manifest.json` is the corpus inventory. A retained input needs a
requirement-target-case filename, requirement IDs already present in the
conformance ledger, provenance, a narrow contract, a class, and its SHA-256.
`python3 scripts/fuzz.py check` rejects missing files, hash drift, noncanonical
ordering, and files absent from the manifest.

Campaign corpus and artifacts are never promoted automatically. Promotion is a
reviewed pull-request change to the input and manifest. Keep the input minimal
and state whether it is a valid, malformed, boundary, or regression case.

## Exclusions

The assembler target accepts synthetic trustworthy timestamps; it does not
obtain timestamps from `SerialTransport`, reconstruct timing hidden in reads, or
verify OS/USB chunk behavior. This package also excludes transport recovery
policy, hosted clients and servers, network I/O, gateways, TLS, and Python bindings.
The client target does not cover late or missing calls of the host; the simulation in the
tests of `rusty-modbus-core` does.
RTU-over-TCP decoder errors terminate the fuzz input because the transport does
not define stream resynchronization after an error. Fuzz execution is internal
repository evidence; it does not establish physical interoperability or formal
conformance status.
