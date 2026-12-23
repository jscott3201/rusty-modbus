"""Tests for both clients over TLS, with a server made of the standard library."""
import shutil
import socket
import ssl
import struct
import subprocess
import threading

import pytest
from rusty_modbus import ClientConfig, ModbusClient, SyncModbusClient, TlsConfig

pytestmark = pytest.mark.skipif(shutil.which("openssl") is None, reason="needs openssl")


def make_certificate(directory, name, extensions, issuer=None):
    key, request = directory / f"{name}.key", directory / f"{name}.csr"
    certificate, options = directory / f"{name}.pem", directory / f"{name}.ext"
    options.write_text(extensions)
    if issuer is None:
        signer = ["-signkey", key]
    else:
        signer = ["-CA", directory / f"{issuer}.pem", "-CAkey", directory / f"{issuer}.key"]
        signer += ["-set_serial", "2"]
    subject = ["-subj", f"/CN={name}"]
    new_key = ["-newkey", "rsa:2048", "-nodes", "-keyout", key]
    for command in (
        ["req", "-new", *new_key, "-out", request, *subject],
        ["x509", "-req", "-in", request, "-days", "2", "-extfile", options, *signer, "-out", certificate],
    ):
        subprocess.run(["openssl", *command], check=True, capture_output=True)


def answer_reads(context, listener):
    """Answers each read of one register with 42, on one connection."""
    connection, _ = listener.accept()
    with context.wrap_socket(connection, server_side=True) as line:
        while len(request := line.recv(12)) == 12:
            transaction, _, _, unit, function = struct.unpack(">HHHBB", request[:8])
            assert function == 3
            line.sendall(struct.pack(">HHHBBBH", transaction, 0, 5, unit, function, 2, 42))


@pytest.fixture
def tls_server(tmp_path):
    make_certificate(tmp_path, "ca", "basicConstraints=critical,CA:TRUE\n")
    make_certificate(tmp_path, "server", "subjectAltName=IP:127.0.0.1\n", issuer="ca")
    make_certificate(tmp_path, "client", "subjectAltName=DNS:client\n", issuer="ca")
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(tmp_path / "server.pem", tmp_path / "server.key")
    context.load_verify_locations(tmp_path / "ca.pem")
    context.verify_mode = ssl.CERT_REQUIRED
    with socket.create_server(("127.0.0.1", 0)) as listener:
        server = threading.Thread(target=answer_reads, args=(context, listener), daemon=True)
        server.start()
        tls = TlsConfig(
            ca_cert=str(tmp_path / "ca.pem"),
            client_cert=str(tmp_path / "client.pem"),
            client_key=str(tmp_path / "client.key"),
        )
        yield "127.0.0.1:{}".format(listener.getsockname()[1]), tls
        server.join(timeout=5)


@pytest.mark.asyncio
async def test_async_client_reads_over_tls(tls_server):
    address, tls = tls_server
    async with await ModbusClient.connect_tls(address, tls=tls) as client:
        assert await client.read_holding_registers(1, 0, 1) == [42]


def test_sync_client_reads_over_tls(tls_server):
    address, tls = tls_server
    config = ClientConfig(timeout_secs=5.0)
    with SyncModbusClient.connect_tls(address, tls=tls, config=config) as client:
        assert client.read_holding_registers(1, 0, 1) == [42]
        assert client.is_connected
    assert not client.is_connected
