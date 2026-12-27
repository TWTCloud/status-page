"""Qualify phase 5 probes through both roles of the actual Linux images."""

import base64
import contextlib
import hashlib
import hmac
from http.client import HTTPConnection, RemoteDisconnected
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import secrets
import socket
import socketserver
import sqlite3
import ssl
import subprocess
import sys
import tempfile
import threading
import time
from urllib.error import HTTPError, URLError
from urllib.request import build_opener, ProxyHandler, Request


LOOPBACK = "127.0.0.1"
DATA = "/var/lib/twt-status"
ORIGIN = "https://fixture.example.com"
MONITORS = "/api/v1/monitors"
COLLECTORS = "/api/v1/collectors"
COMPONENT_KEYS = {
    "id", "name", "description", "status", "group", "group_id",
    "position", "updated_at", "data_delayed",
}

EMBED_KEYS = {
    "id", "name", "status", "label", "color", "uptime_percent", "response_time_ms", "data_delayed",
}


def run(*args, check=True):
    result = subprocess.run(args, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                            check=False, text=True, timeout=30)
    if check and result.returncode:
        # Docker diagnostics and argv can carry fixture file locations or values.
        raise RuntimeError(f"{args[0]} {args[1]} exited {result.returncode}")
    return result.stdout.strip()


def docker(*args, check=True):
    return run("docker", *args, check=check)


def until(predicate, seconds=30, label="condition"):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if result := predicate():
            return result
        time.sleep(0.1)
    raise AssertionError(f"timed out waiting for {label}")


class QuietHTTP(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass


class Origin(QuietHTTP):
    def do_GET(self):
        data = b'{"value":"ready"}'
        self.send_response(200)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


class Edge(QuietHTTP):
    def forward(self):
        size = int(self.headers.get("Content-Length", 0))
        data = self.rfile.read(size)
        try:
            with contextlib.closing(HTTPConnection(LOOPBACK, self.server.upstream, timeout=35)) as upstream:
                upstream.request(self.command, self.path, data, dict(self.headers))
                response = upstream.getresponse()
                body = response.read()
                self.send_response(response.status)
                for name, value in response.getheaders():
                    if name.lower() not in ("connection", "transfer-encoding", "content-length"):
                        self.send_header(name, value)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
        except (RemoteDisconnected, ConnectionResetError, BrokenPipeError):
            # A long poll can be in flight when either role is stopped.
            self.close_connection = True

    do_GET = forward
    do_POST = forward


class ThreadedTCP(socketserver.ThreadingTCPServer):
    daemon_threads = True


class Dialogue(socketserver.StreamRequestHandler):
    def handle(self):
        self.request.settimeout(4)
        match self.server.protocol:
            case "port":
                return
            case "smtp":
                self.wfile.write(b"220 example.com ready\r\n")
                if self.rfile.readline(512).startswith(b"EHLO "):
                    self.wfile.write(b"250 example.com\r\n")
                    self.rfile.readline(512)
            case "redis":
                if self.rfile.read(14) == b"*1\r\n$4\r\nPING\r\n":
                    self.wfile.write(b"+PONG\r\n")
            case "mqtt":
                header = self.rfile.read(2)
                if len(header) == 2 and header[0] == 0x10 and 0 < header[1] < 128:
                    self.rfile.read(header[1])
                    self.wfile.write(b"\x20\x02\x00\x00")
            case "sip" | "websocket":
                headers = {}
                request = self.rfile.readline(4096)
                for _ in range(32):
                    line = self.rfile.readline(4096)
                    if line in (b"\r\n", b""):
                        break
                    key, value = line.split(b":", 1)
                    headers[key.lower()] = value.strip()
                if self.server.protocol == "sip":
                    assert request.startswith(b"OPTIONS ")
                    reply = b"SIP/2.0 200 OK\r\n" + b"\r\n".join(
                        key + b": " + headers[key] for key in (b"via", b"from", b"to", b"call-id", b"cseq")
                    ) + b"\r\nContent-Length: 0\r\n\r\n"
                else:
                    key = headers[b"sec-websocket-key"] + b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
                    accept = base64.b64encode(hashlib.sha1(key).digest())
                    reply = (b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n"
                             b"Connection: Upgrade\r\nSec-WebSocket-Accept: " + accept + b"\r\n\r\n")
                self.wfile.write(reply)


@contextlib.contextmanager
def serve(server):
    with server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server.server_address[1]
        finally:
            server.shutdown()
            thread.join()


def peers(stack, external):
    origin = stack.enter_context(serve(ThreadingHTTPServer((LOOPBACK, 0), Origin)))
    ports = {}
    for protocol in ("port", "smtp", "redis", "mqtt", "sip", "websocket"):
        server = ThreadedTCP((LOOPBACK, 0), Dialogue)
        server.protocol = protocol
        ports[protocol] = stack.enter_context(serve(server))
    # Keep a TCP port bound without a listener. The SQL, AMQP and gRPC
    # interoperability tests run against their own fixtures in phase5-probes.
    refused = stack.enter_context(socket.socket())
    refused.bind((LOOPBACK, 0))
    silent = stack.enter_context(socket.socket(type=socket.SOCK_DGRAM))
    silent.bind((LOOPBACK, 0))
    no_tcp = refused.getsockname()[1]
    no_udp = silent.getsockname()[1]
    plain = {"mode": "plain"}
    def endpoint(port):
        return {"host": LOOPBACK, "port": port}
    def tcp():
        return endpoint(no_tcp)
    def kafka(name):
        port = int((external / f"kafka-{name}.port").read_text())
        return {"bootstrap": [endpoint(port)], "topic": "probe-topic-canary", "partition": 0, "tls": plain}
    def sql():
        return {**tcp(), "database": "fixture", "tls": plain}

    url = f"http://fixture.example.com:{origin}/"
    builtin = [
        ("http", "http", {"url": url}, True),
        ("keyword", "keyword", {"http": {"url": url}, "check": {"keyword": "ready"}}, True),
        ("json", "json-query", {"http": {"url": url}, "check": {"path": "$.value", "operator": "==", "expected": "ready"}}, True),
        ("proxy", "http", {"url": "http://origin.example.com/",
                          "proxy": {**endpoint(origin), "scheme": "http"}}, True),
        ("port", "port", endpoint(ports["port"]), True),
        ("smtp", "smtp", {**endpoint(ports["smtp"]), "tls": "plain"}, True),
        ("radius", "radius", {**endpoint(no_udp), "username": secrets.token_hex(8),
                              "password": secrets.token_hex(16), "shared_secret": secrets.token_hex(16)}, False),
        ("sip", "sip-options", {**endpoint(ports["sip"]), "uri": "sip:fixture@example.com",
                               "transport": "tcp"}, True),
        ("websocket", "websocket-upgrade", {"url": f"ws://fixture.example.com:{ports['websocket']}/"}, True),
    ]
    optional = [
        ("snmp", "snmp", {**endpoint(no_udp), "version": "v2c", "oid": "1.3.6.1.2.1.1.1.0",
                         "community": secrets.token_hex(16), "condition": {"operator": "equals", "value": 1}}, False),
        ("mysql", "mysql", sql(), False),
        ("postgres", "postgres", sql(), False),
        ("sqlserver", "sqlserver", {**sql(), "tls": {"mode": "verified"},
                                   "username": secrets.token_hex(8), "password": secrets.token_hex(16)}, False),
        ("mongodb", "mongodb", json.loads((external / "mongo.json").read_text()), True),
        ("redis", "redis", {**endpoint(ports["redis"]), "tls": plain}, True),
        ("grpc", "grpc-keyword", {"address": tcp(), "service": "Check", "method": "Read", "tls": plain,
                                 "schema": {"format": "proto_files", "files": {"check.proto":
                                     'syntax = "proto3"; message Input {} message Output {string value=1;} '
                                     'service Check {rpc Read(Input) returns (Output);}'}},
                                 "request": "{}", "keyword": "ready"}, False),
        ("mqtt", "mqtt", {**endpoint(ports["mqtt"]), "tls": plain}, True),
        ("rabbitmq", "rabbitmq", {**tcp(), "virtual_host": "/", "tls": {"mode": "verified"},
                                   "username": secrets.token_hex(8), "password": secrets.token_hex(16)}, False),
        ("kafka", "kafka-producer", kafka("ok"), True),
    ]
    def stalled(role):
        return ("kafka-stall", "kafka-producer", kafka(f"stall-{role}"), False)

    return builtin, optional, stalled


class Server:
    def __init__(self, stack, image, work, name):
        self.name = name
        self.session = secrets.token_urlsafe(32)
        tag = hmac.new(self.session.encode(), b"status-page browser CSRF v1", hashlib.sha256).digest()
        self.csrf = base64.urlsafe_b64encode(tag).decode().rstrip("=")
        with socket.socket() as reserve:
            reserve.bind((LOOPBACK, 0))
            self.port = reserve.getsockname()[1]
        settings = work / f"{name}.json"
        settings.write_text(json.dumps({"listen": f"{LOOPBACK}:{self.port}", "data_dir": DATA,
                                       "secret_key_file": f"{DATA}/instance.key", "public_url": ORIGIN}))
        settings.chmod(0o444)
        container(stack, image, name, ["server", "--settings", "/etc/twt-status/qualification.json"],
                  ["--mount", f"type=bind,source={settings},target=/etc/twt-status/qualification.json,readonly"])
        until(lambda: self.request("/healthz", public=True, retry=True), label="server health")
        mount = docker("volume", "inspect", "--format", "{{.Mountpoint}}", name)
        self.db = Path(mount) / "status-page.sqlite3"
        with contextlib.closing(sqlite3.connect(self.db, timeout=3)) as db, db:
            account = db.execute(
                "INSERT INTO account (email, password_hash, created_at) VALUES ('owner@example.com', '', unixepoch())"
            ).lastrowid
            db.execute("INSERT INTO membership VALUES (1, ?, 'owner', unixepoch())", (account,))
            db.execute("""INSERT INTO account_session
                (account_id, token_hash, authenticated_at, created_at, last_seen_at, reauthenticated_at)
                VALUES (?, ?, unixepoch(), unixepoch(), unixepoch(), unixepoch())""",
                (account, hashlib.sha256(self.session.encode()).digest()))

    def request(self, path, body=None, *, status=200, public=False, retry=False):
        headers = {"Host": "fixture.example.com"}
        if not public:
            headers.update({"Cookie": f"__Host-sp_session={self.session}", "Origin": ORIGIN,
                            "X-CSRF-Token": self.csrf, "X-Organisation": "default",
                            "Idempotency-Key": secrets.token_hex(16)})
        data = None
        if body is not None:
            data = json.dumps(body).encode()
            headers["Content-Type"] = "application/json"
        request = Request(f"http://{LOOPBACK}:{self.port}{path}", data=data, headers=headers)
        try:
            response = build_opener(ProxyHandler({})).open(request, timeout=5)
        except HTTPError as error:
            response = error
        except (URLError, ConnectionError):
            if retry:
                return None
            raise RuntimeError("fixture HTTP transport failed") from None
        with response:
            payload = response.read()
            if response.status != status:
                problem = json.loads(payload) if "application/problem+json" in response.headers.get("Content-Type", "") else {}
                fields = [(entry["field"], entry["code"]) for entry in problem.get("errors", [])]
                raise AssertionError((path, response.status, status, problem.get("code"), fields))
            return json.loads(payload) if payload else None

    def monitor(self, case, location=None, status=201):
        name, kind, spec, _ = case
        data = {"name": name, "interval": 20, "timeout": 3, "kind": {"type": kind, "spec": spec}}
        if location is not None:
            data["name"] = f"remote-{name}"
            data["location_id"] = location
        return self.request(MONITORS, data, status=status)

    def query(self, sql, args=()):
        with contextlib.closing(sqlite3.connect(f"{self.db.as_uri()}?mode=ro", uri=True, timeout=3)) as db:
            return db.execute(sql, args).fetchall()

    def recent(self, ids, location):
        source = "JOIN collector_receipt r ON r.uuid=h.uuid AND r.collector_id=?" if location else ""
        args = ([location] if location else []) + list(ids)
        placeholders = ",".join("?" for _ in ids)
        return self.query(f"""SELECT h.monitor_id, h.status, h.msg FROM heartbeat h {source}
            WHERE h.monitor_id IN ({placeholders}) ORDER BY h.time, h.rowid""", args)


def container(stack, image, name, command, options):
    assert docker("image", "inspect", "--format", "{{.Config.User}}", image) == "65532:65532"
    stack.callback(docker, "volume", "rm", "-f", name, check=False)
    stack.callback(docker, "rm", "-f", name, check=False)
    docker("run", "-d", "--name", name, "--read-only", "--network", "host", "--cap-drop", "ALL",
           "--security-opt", "no-new-privileges:true", "--no-healthcheck",
           "--add-host", f"fixture.example.com:{LOOPBACK}", "--env", f"TMPDIR={DATA}",
           "--mount", f"type=volume,source={name},target={DATA}", *options, image, *command)


def agent(stack, image, work, server, name, tls, cert):
    collection = server.request(COLLECTORS, {"name": name}, status=201)["id"]
    result = server.request(f"{COLLECTORS}/{collection}/pair", {}, status=201)
    token = work / f"{name}.token"
    token.write_text(result["token"] + "\n")
    os.chown(token, 65532, 65532)
    token.chmod(0o400)
    edge = ThreadingHTTPServer((LOOPBACK, 0), Edge)
    edge.upstream = server.port
    edge.socket = tls.wrap_socket(edge.socket, server_side=True)
    port = stack.enter_context(serve(edge))
    container(stack, image, name, ["agent", "--server-url", f"{ORIGIN}:{port}",
                                  "--token-file", "/run/fixture-token", "--data-dir", DATA],
              ["--mount", f"type=bind,source={token},target=/run/fixture-token,readonly",
               "--mount", f"type=bind,source={cert},target=/run/fixture-ca,readonly",
               "--env", "TWT_STATUS_AGENT_CA_FILE=/run/fixture-ca"])
    until(lambda: server.query("SELECT capabilities_json FROM collector_contact WHERE collector_id = ?", (collection,)),
          label="agent offer")
    return collection


def container_process(name):
    pid = int(docker("inspect", "--format", "{{.State.Pid}}", name))
    assert pid > 0, "the image role stopped during qualification"
    return Path(f"/proc/{pid}")


def children_of(process):
    children = set()
    for task in (process / "task").iterdir():
        try:
            children.update(process.parent / pid for pid in (task / "children").read_text().split())
        except (FileNotFoundError, ProcessLookupError):
            continue  # The thread stopped between listing and reading.
    return children


def kafka_workers(children):
    workers = set()
    for child in children:
        try:
            command = (child / "cmdline").read_bytes().split(b"\0")
        except (FileNotFoundError, ProcessLookupError):
            continue
        if b"--internal-kafka-probe" in command:
            workers.add(child)
    return workers


def check_workers(container_name, external, role):
    process = container_process(container_name)
    until((external / f"kafka-stalled-{role}").is_file, label="stalled Kafka metadata request")
    observed = until(lambda: kafka_workers(children_of(process)), seconds=1, label="running Kafka child")

    def workers_reaped():
        children = children_of(process)
        # A zombie has no command line but still appears in the parent's child list.
        return not (observed & children or kafka_workers(children))

    until(workers_reaped, seconds=3, label="Kafka worker reaping")
    time.sleep(0.4)
    assert workers_reaped(), "Kafka worker survived or restarted after the deadline"
    assert (external / f"kafka-closed-{role}").is_file(), "Kafka broker sockets survived the deadline"


def assert_results(server, ids, location=None):
    def collected():
        rows = server.recent(ids, location)
        return rows if len({row[0] for row in rows}) == len(ids) else None

    try:
        rows = until(collected, seconds=45, label="normal probe heartbeats")
    except AssertionError:
        seen = {row[0] for row in server.recent(ids, location)}
        missing = [ids[identifier][0] for identifier in ids.keys() - seen]
        role = "agent" if location is not None else "server"
        raise AssertionError(f"{role} did not record results for {missing}") from None
    for identifier, status, message in rows:
        name, up = ids[identifier]
        assert status == int(up), (name, status)
        if location is not None:
            # Agent envelopes retain the status but discard the probe message.
            assert message == ("Probe succeeded" if up else "Probe failed"), name
        elif name == "kafka-stall":
            assert message == "timeout", "Kafka stall did not exhaust the probe deadline"
        elif not up:
            assert message in {"connection refused", "connection failed", "unexpected reply", "timeout"}, name
    for identifier, (name, _) in ids.items():
        if name == "mongodb":
            assert server.query("SELECT not_after FROM monitor_tls WHERE monitor_id = ?", (identifier,)), name


def publish_samples(server, ids):
    page = server.request("/api/v1/pages", {"slug": "fixture", "title": "Fixture", "visibility": "unlisted"}, status=201)
    components = f"/api/v1/pages/{page['id']}/components"
    public = []
    for index, identifier in enumerate(ids, 1):
        info = server.request(components, {"monitor_id": identifier, "name": f"Check {index}", "published": True}, status=201)
        public.append(info["public_id"])
    server.request(f"/api/v1/pages/{page['id']}/publish", {})
    summary = server.request("/p/fixture/summary.json", public=True)
    by_id = {entry["id"]: entry for entry in summary["components"]}
    assert set(by_id) == set(public)
    for identifier in public:
        component = by_id[identifier]
        result = server.request(f"/p/fixture/components/{identifier}.json", public=True)
        assert set(component) == COMPONENT_KEYS
        assert set(result) == EMBED_KEYS
        assert result["status"] == component["status"]
        assert result["status"] in ("operational", "major_outage"), result["status"]


def measure_rss(name, seconds):
    process = container_process(name)

    def rss_bytes(instance):
        try:
            rss = next(line for line in (instance / "status").read_text().splitlines() if line.startswith("VmRSS:"))
            return int(rss.split()[1]) * 1024
        except (FileNotFoundError, ProcessLookupError, StopIteration):
            return 0  # A Kafka worker can exit during sampling.

    deadline = time.monotonic() + seconds
    peak = 0
    while time.monotonic() < deadline:
        peak = max(peak, rss_bytes(process) + sum(rss_bytes(child) for child in children_of(process)))
        time.sleep(0.25)
    assert peak > 0, "server RSS could not be sampled"
    return peak


def exercise(stack, work, server_image, agent_image, cases, tls, cert, external, full_server):
    suffix = secrets.token_hex(5)
    server_name = f"phase5-server-{suffix}"
    agent_name = f"phase5-agent-{suffix}"
    server = Server(stack, server_image, work, server_name)
    location = agent(stack, agent_image, work, server, agent_name, tls, cert)
    builtin, optional, stalled = cases
    remote = builtin if full_server else builtin + optional
    local = builtin + optional if full_server else builtin
    missing = optional[5]
    unsupported = server.monitor(missing, location if full_server else None, status=422)
    assert unsupported["errors"][0]["code"] == "location_unsupported_kind"
    active = list(local)
    for index in range(20 - len(active)):
        _, kind, spec, up = builtin[index % len(builtin)]
        active.append((f"extra-{index}", kind, spec, up))
    local_ids = {server.monitor(case)["id"]: (case[0], case[3]) for case in active}
    rss = measure_rss(server_name, 21)
    build = "candidate" if full_server else "minimal"
    print(f"{build}: server RSS with 20 active monitors: {rss} bytes", flush=True)
    assert_results(server, local_ids)
    publish_samples(server, local_ids)

    # Kafka's success and timeout run in each role, using the exact same image
    # and executable. Trigger the stalled check after the 20-monitor sample.
    stalled_role = server_name if full_server else agent_name
    remote_ids = {server.monitor(case, location)["id"]: (case[0], case[3]) for case in remote}
    stall_location = None if full_server else location
    role = "server" if full_server else "agent"
    stalled_case = stalled(role)
    stall_id = server.monitor(stalled_case, stall_location)["id"]
    check_workers(stalled_role, external, role)
    assert_results(server, {stall_id: (stalled_case[0], stalled_case[3])}, stall_location)
    assert_results(server, remote_ids, location)
    return rss


def main():
    candidate, sparse, external, output = sys.argv[1:]
    external = Path(external)
    with tempfile.TemporaryDirectory() as temporary, contextlib.ExitStack() as fixtures:
        work = Path(temporary)
        ca, ca_key = work / "ca.pem", work / "ca.key"
        leaf, key, csr = work / "edge.pem", work / "edge.key", work / "edge.csr"
        run("openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
            "-subj", "/CN=Phase 5 fixture CA", "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign", "-keyout", str(ca_key), "-out", str(ca))
        run("openssl", "req", "-new", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=fixture.example.com",
            "-keyout", str(key), "-out", str(csr))
        extensions = work / "edge.ext"
        extensions.write_text("subjectAltName=DNS:fixture.example.com\nextendedKeyUsage=serverAuth\n")
        run("openssl", "x509", "-req", "-in", str(csr), "-CA", str(ca), "-CAkey", str(ca_key),
            "-CAcreateserial", "-days", "1", "-extfile", str(extensions), "-out", str(leaf))
        ca.chmod(0o444)
        tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        tls.minimum_version = ssl.TLSVersion.TLSv1_2
        tls.load_cert_chain(leaf, key)
        cases = peers(fixtures, external)
        measurements = {}
        for role, server_image, agent_image, full in (
            ("candidate", candidate, sparse, True), ("minimal", sparse, candidate, False)
        ):
            with contextlib.ExitStack() as deployment:
                measurements[role] = exercise(deployment, work, server_image, agent_image, cases, tls, ca, external, full)
                print(f"{role}: both image roles exercised", flush=True)
        Path(output).write_text(json.dumps(measurements))


if __name__ == "__main__":
    main()
