//! RTU-over-TCP client latency benchmarks — single request round-trip.

use criterion::{Criterion, criterion_group, criterion_main};
use rusty_modbus_benchmarks::helpers::{current_rss_bytes, make_store};
use rusty_modbus_benchmarks::rtu_helpers::{make_rtu_tcp_client, make_rtu_tcp_server};
use rusty_modbus_types::UnitId;
use tokio::runtime::Runtime;

fn bench_rtu_tcp_read_holding_registers_latency(c: &mut Criterion) {
    let rt = Runtime::new().unwrap();
    let store = make_store();
    let (server_handle, addr) = rt.block_on(make_rtu_tcp_server(store));
    let client = rt.block_on(make_rtu_tcp_client(addr));
    let rss_before = current_rss_bytes();

    c.bench_function("rtu_tcp_read_holding_registers_latency", |b| {
        let client = &client;
        b.to_async(&rt).iter(|| async move {
            client
                .read_holding_registers(UnitId(1), 0, 10)
                .await
                .unwrap();
        });
    });

    let rss_after = current_rss_bytes();
    eprintln!(
        "RSS: before={}KB after={}KB delta={}KB",
        rss_before / 1024,
        rss_after / 1024,
        (rss_after as i64 - rss_before as i64) / 1024
    );
    server_handle.abort();
}

fn bench_rtu_tcp_write_single_register_latency(c: &mut Criterion) {
    let rt = Runtime::new().unwrap();
    let store = make_store();
    let (server_handle, addr) = rt.block_on(make_rtu_tcp_server(store));
    let client = rt.block_on(make_rtu_tcp_client(addr));

    c.bench_function("rtu_tcp_write_single_register_latency", |b| {
        let client = &client;
        b.to_async(&rt).iter(|| async move {
            client
                .write_single_register(UnitId(1), 0, 0x1234)
                .await
                .unwrap();
        });
    });

    server_handle.abort();
}

fn bench_rtu_tcp_read_coils_latency(c: &mut Criterion) {
    let rt = Runtime::new().unwrap();
    let store = make_store();
    let (server_handle, addr) = rt.block_on(make_rtu_tcp_server(store));
    let client = rt.block_on(make_rtu_tcp_client(addr));

    c.bench_function("rtu_tcp_read_coils_latency", |b| {
        let client = &client;
        b.to_async(&rt).iter(|| async move {
            client.read_coils(UnitId(1), 0, 100).await.unwrap();
        });
    });

    server_handle.abort();
}

fn bench_rtu_tcp_write_multiple_registers_latency(c: &mut Criterion) {
    let rt = Runtime::new().unwrap();
    let store = make_store();
    let (server_handle, addr) = rt.block_on(make_rtu_tcp_server(store));
    let client = rt.block_on(make_rtu_tcp_client(addr));
    let values: Vec<u16> = (0..10).collect();

    c.bench_function("rtu_tcp_write_multiple_registers_latency", |b| {
        b.to_async(&rt).iter(|| async {
            let written = client.write_multiple_registers(UnitId(1), 0, &values);
            written.await.unwrap();
        });
    });

    server_handle.abort();
}

criterion_group!(
    benches,
    bench_rtu_tcp_read_holding_registers_latency,
    bench_rtu_tcp_write_single_register_latency,
    bench_rtu_tcp_read_coils_latency,
    bench_rtu_tcp_write_multiple_registers_latency,
);
criterion_main!(benches);
