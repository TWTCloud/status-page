#!/usr/bin/env python3
"""Upgrades a real 1.3.0 installation to the given image by hand, then goes back to 1.3.0.

1.3.0 was named status-page: its commands use other directories, variables and program names.
Its own update button is covered by docker-update-test.sh.
"""

import base64
from contextlib import ExitStack, closing
from http.client import HTTPConnection, HTTPException
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import hashlib
import hmac
import json
import os
from pathlib import Path
import re
import secrets
import ssl
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import urlencode

STABLE = "ghcr.io/twtcloud/status-page@sha256:1415f3ad3c06a5cae4e402a47a01e072434072e9d742dcbd2ef34311b0c45d2d"
TOOLS = "alpine:3.24@sha256:f59abe656b692d901e184be3445e084786602108599d2a51d229c0f5a48c71bf"
FORMER, CURRENT = "status-page", "twt-status"
ORIGIN = "https://status.example.test"
EMAIL, PASSWORD = "owner@example.test", "A fictitious upgrade password"
SERVICE = base64.b64encode(b"probe:A fictitious service password").decode()
PREFIX = f"twt-status-upgrade-{os.getpid()}"
COMPOSE = """
name: status-page
services:
  status-page:
    image: "${STATUS_PAGE_IMAGE}"
    read_only: true
    cap_drop: [ALL]
    security_opt: ["no-new-privileges:true"]
    sysctls:
      net.ipv4.ping_group_range: "65532 65532"
    ports:
      - "127.0.0.1:8787:8788"
    volumes:
      - status-data:/var/lib/status-page
    healthcheck:
      test: ["CMD", "/usr/local/bin/status-page", "healthcheck"]
volumes:
  status-data:
"""


def docker(*args, check=True, **options):
    result = subprocess.run(["docker", *args], capture_output=True, text=True, timeout=180, **options)
    if check and result.returncode:
        raise RuntimeError(f"docker {args[0]} exited {result.returncode}: {result.stderr[-2000:]}")
    return (result.stdout + result.stderr if not check else result.stdout).strip()


def until(predicate, label, seconds=90):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if result := predicate():
            return result
        time.sleep(0.5)
    raise AssertionError(f"timed out waiting for {label}")


class Service(BaseHTTPRequestHandler):
    """The monitored service. It is up only for a check that carries the saved password."""

    def do_GET(self):
        known = self.headers["Authorization"] == f"Basic {SERVICE}"
        if known:
            self.server.checks.append(self.path)
        self.send_response(200 if known else 401)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def log_message(self, *_):
        pass


class Edge(BaseHTTPRequestHandler):
    """The HTTPS proxy a collector reaches the server through."""

    def forward(self):
        data = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        try:
            with closing(HTTPConnection(self.server.upstream, timeout=40)) as upstream:
                upstream.request(self.command, self.path, data, dict(self.headers))
                response = upstream.getresponse()
                body = response.read()
        except (OSError, HTTPException):
            self.close_connection = True
            return
        self.send_response(response.status)
        for name, value in response.getheaders():
            if name.lower() not in ("connection", "transfer-encoding", "content-length"):
                self.send_header(name, value)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    do_GET = do_POST = forward

    def log_message(self, *_):
        pass


def serve(stack, server):
    threading.Thread(target=server.serve_forever, daemon=True).start()
    stack.callback(server.shutdown)
    return server


class Installation:
    def __init__(self, name, address):
        self.name, self.address = name, address
        self.cookie, self.csrf = "", ""

    def request(self, method, path, body=None, form=False, status=200):
        headers = {"Host": "status.example.test", "Origin": ORIGIN, "Cookie": self.cookie,
                   "X-CSRF-Token": self.csrf, "X-Organisation": "default", "Accept-Language": "en",
                   "Idempotency-Key": secrets.token_hex(16)}
        data = None
        if body is not None:
            headers["Content-Type"] = "application/x-www-form-urlencoded" if form else "application/json"
            data = urlencode(body) if form else json.dumps(body)
        with closing(HTTPConnection(self.address, timeout=10)) as client:
            client.request(method, path, data, headers)
            response = client.getresponse()
            text = response.read().decode()
            assert response.status == status, (method, path, response.status, text[:500])
            for cookie in response.headers.get_all("Set-Cookie") or []:
                # Signing in also clears the cookie of the step before it.
                if not cookie.split(";")[0].endswith("="):
                    self.cookie = cookie.split(";")[0]
            return text

    def sign_in(self):
        self.cookie = self.csrf = ""
        self.csrf = json.loads(self.request("GET", "/api/v1/auth/pre-session"))["csrf_token"]
        self.open_session("/api/v1/auth/sign-in", {"email": EMAIL, "password": PASSWORD})

    def confirm_identity(self):
        self.open_session("/api/v1/account/reauthenticate", {"password": PASSWORD}, status=204)

    def open_session(self, path, body, **options):
        self.request("POST", path, body, **options)
        session = self.cookie.split("=", 1)[1]
        tag = hmac.new(session.encode(), b"status-page browser CSRF v1", hashlib.sha256).digest()
        self.csrf = base64.urlsafe_b64encode(tag).decode().rstrip("=")


class Upgrade:
    def __init__(self, stack, work, service):
        self.stack, self.service, self.count = stack, service, 0
        self.settings = work / "settings.json"
        # The settings of 1.3.0, unchanged in every case.
        self.settings.write_text(json.dumps({
            "listen": "0.0.0.0:8787", "public_url": ORIGIN, "data_dir": f"/var/lib/{FORMER}",
            "secret_key_file": f"/var/lib/{FORMER}/instance.key",
        }))
        self.settings.chmod(0o444)

    def volume(self, source=None):
        self.count += 1
        name = f"{PREFIX}-{self.count}"
        docker("volume", "create", name)
        self.stack.callback(docker, "volume", "rm", "-f", name, check=False)
        if source:
            docker("run", "--rm", "--mount", f"type=volume,source={source},target=/from,readonly",
                   "--mount", f"type=volume,source={name},target=/to", TOOLS, "cp", "-a", "/from/.", "/to/")
        return name

    def options(self, volume, names):
        return ["--read-only", "--cap-drop", "ALL", "--security-opt", "no-new-privileges:true",
                "--mount", f"type=volume,source={volume},target=/var/lib/{names}",
                "--mount", f"type=bind,source={self.settings},target=/etc/{names}/settings.json,readonly"]

    def run(self, image, volume, names, *command):
        self.count += 1
        name = f"{PREFIX}-{self.count}"
        self.stack.callback(docker, "rm", "-fv", name, check=False)
        docker("run", "-d", "--name", name, "--publish", "127.0.0.1::8787",
               "--add-host", "service.example.test:host-gateway", "--add-host", "status.example.test:host-gateway",
               *self.options(volume, names), image, *command)
        return name

    def start(self, image, volume, names):
        name = self.run(image, volume, names)

        def state():
            value = docker("inspect", "--format", "{{.State.Status}} {{.State.Health.Status}}", name)
            assert value.startswith("running"), docker("logs", name, check=False)[-3000:]
            return value == "running healthy"

        until(state, f"{image} with the names of {names}")
        return Installation(name, docker("port", name, "8787/tcp"))

    def check(self, installation):
        """What an owner had in 1.3.0: account, monitor and its password, page, mail relay."""
        installation.sign_in()
        assert '"Example service"' in installation.request("GET", "/api/v1/monitors")
        assert '"example-page"' in installation.request("GET", "/api/v1/pages")
        settings = installation.request("GET", "/platform/settings")
        assert "relay.example.test" in settings and "relay-user" in settings
        self.wait_check("/")

    def wait_check(self, path):
        self.service.checks.clear()
        until(lambda: path in self.service.checks, f"the saved password at {path} on the monitored service")


def monitor(name, port, path, **fields):
    username, password = base64.b64decode(SERVICE).decode().split(":")
    return {"name": name, "interval": 20, "timeout": 3, "kind": {"type": "http", "spec": {
        "url": f"http://service.example.test:{port}{path}",
        "basic_auth": {"username": username, "password": password},
    }}, **fields}


def fill(installation, port):
    installation.sign_in()
    installation.request("POST", "/api/v1/monitors", monitor("Example service", port, "/"), status=201)
    installation.request("POST", "/api/v1/pages", {
        "title": "Example page", "slug": "example-page", "visibility": "public", "locale": "en",
    }, status=201)
    page = installation.request("GET", "/platform/settings")
    installation.request("POST", "/platform/settings/smtp", {
        "csrf_token": installation.csrf, "revision": re.search(r'name="revision" value="(\d+)"', page)[1],
        "host": "relay.example.test", "port": "", "tls": "starttls", "from": "status@example.test",
        "username": "relay-user", "password": "A fictitious relay password",
    }, form=True)


def certificate(work):
    def openssl(*args):
        subprocess.run(["openssl", *args], cwd=work, check=True, capture_output=True)

    openssl("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1", "-subj", "/CN=fixture authority",
            "-keyout", "authority.key", "-out", "authority.pem")
    openssl("req", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=status.example.test",
            "-keyout", "server.key", "-out", "server.csr")
    (work / "server.ext").write_text(
        "subjectAltName=DNS:status.example.test\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n")
    openssl("x509", "-req", "-days", "1", "-in", "server.csr", "-extfile", "server.ext", "-out", "server.pem",
            "-CA", "authority.pem", "-CAkey", "authority.key", "-CAcreateserial")
    (work / "authority.pem").chmod(0o644)
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.minimum_version = ssl.TLSVersion.TLSv1_2
    context.load_cert_chain(work / "server.pem", work / "server.key")
    return context


def collector(stack, work, upgrade, server, candidate):
    """A 1.3.0 collector works with the upgraded server, and is upgraded after it."""
    edge = ThreadingHTTPServer(("0.0.0.0", 0), Edge)
    edge.upstream = server.address
    edge.socket = certificate(work).wrap_socket(edge.socket, server_side=True)
    serve(stack, edge)
    identifier = json.loads(server.request("POST", "/api/v1/collectors", {"name": "Example site"}, status=201))["id"]
    server.confirm_identity()
    paired = json.loads(server.request("POST", f"/api/v1/collectors/{identifier}/pair", {}, status=201))
    volume = upgrade.volume()
    docker("run", "--rm", "-i", "--mount", f"type=volume,source={volume},target=/data", TOOLS, "sh", "-c",
           "umask 077; cat > /data/token; chown -R 65532:65532 /data", input=paired["token"] + "\n")
    server.request("POST", "/api/v1/monitors", monitor(
        "Remote service", upgrade.service.server_port, "/remote", location_id=identifier), status=201)
    for image in (STABLE, candidate):
        name = f"{PREFIX}-collector"
        stack.callback(docker, "rm", "-fv", name, check=False)
        docker("run", "-d", "--name", name, "--read-only", "--cap-drop", "ALL",
               "--security-opt", "no-new-privileges:true",
               "--add-host", "service.example.test:host-gateway", "--add-host", "status.example.test:host-gateway",
               "--mount", f"type=volume,source={volume},target=/var/lib/{FORMER}",
               "--mount", f"type=bind,source={work / 'authority.pem'},target=/run/authority.pem,readonly",
               "--env", "STATUS_PAGE_AGENT_CA_FILE=/run/authority.pem", image,
               "agent", "--server-url", f"{ORIGIN}:{edge.server_port}",
               "--token-file", f"/var/lib/{FORMER}/token", "--data-dir", f"/var/lib/{FORMER}")
        try:
            upgrade.wait_check("/remote")
        except AssertionError:
            print(docker("logs", name, check=False)[-3000:], file=sys.stderr)
            raise
        docker("rm", "-fv", name)


def compose(stack, work, candidate):
    """The example of 1.3.0, then the current one under the former project name."""
    former = work / "compose.yaml"
    former.write_text(COMPOSE)
    current = Path(__file__).resolve().parents[1] / "examples/compose.yaml"

    def run(file, *args):
        # The project name comes first from the command: both files are in use here.
        return docker("compose", "-p", PREFIX, "-f", str(file), *args, env={
            **os.environ, "STATUS_PAGE_IMAGE": STABLE, "TWT_STATUS_IMAGE": candidate, "TWT_STATUS_UPDATE_CHECK": "0",
        })

    def key(service):
        copy = work / f"{service}.key"
        docker("cp", f"{PREFIX}-{service}-1:/var/lib/{service}/instance.key", str(copy))
        return copy.read_bytes()

    stack.callback(run, current, "down", "--volumes", "--remove-orphans")
    run(former, "up", "-d", "--wait")
    before = key(FORMER)
    run(former, "down")
    run(current, "up", "-d", "--wait")
    assert key(CURRENT) == before, "The current Compose example started on another volume"


def main(candidate):
    version = docker("run", "--rm", candidate, "--version")
    with ExitStack() as stack:
        work = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        work.chmod(0o755)
        service = ThreadingHTTPServer(("0.0.0.0", 0), Service)
        service.checks = []
        serve(stack, service)
        upgrade = Upgrade(stack, work, service)

        original = upgrade.volume()
        tool = ["--mount", f"type=volume,source={original},target=/data", "--user", "65532:65532"]
        docker("run", "--rm", *upgrade.options(original, FORMER), STABLE, "migrate")
        docker("run", "--rm", "-i", *tool, TOOLS, "sh", "-c", "umask 077; cat > /data/password", input=PASSWORD + "\n")
        docker("run", "--rm", *upgrade.options(original, FORMER), STABLE, "create-admin", "--email", EMAIL,
               "--password-file", f"/var/lib/{FORMER}/password")
        docker("run", "--rm", *tool, TOOLS, "rm", "/data/password")
        installation = upgrade.start(STABLE, original, FORMER)
        fill(installation, service.server_port)
        upgrade.check(installation)
        docker("stop", installation.name)
        print("1.3.0 holds an account, a monitor with a password, a page and a mail relay.")

        upgraded = upgrade.volume(original)
        for volume, names in ((upgraded, FORMER), (upgrade.volume(original), CURRENT)):
            installation = upgrade.start(candidate, volume, names)
            for program in (FORMER, CURRENT):
                shown = docker("exec", installation.name, f"/usr/local/bin/{program}", "--version")
                assert shown == version, (program, shown)
            upgrade.check(installation)
            if names == FORMER:
                collector(stack, work, upgrade, installation, candidate)
                print("A 1.3.0 collector worked with it, then so did its replacement.")
            docker("stop", installation.name)
            print(f"{version} kept everything with the {names} directories.")

        # Going back needs the copy made before the upgrade.
        refused = upgrade.run(STABLE, upgraded, FORMER)
        assert docker("wait", refused) != "0", "1.3.0 started on an upgraded database"
        assert "schema is newer" in docker("logs", refused, check=False)
        upgrade.check(upgrade.start(STABLE, original, FORMER))
        print("1.3.0 refused the upgraded database and started again on the copy.")

        compose(stack, work, candidate)
        print("The current Compose example kept the volume of 1.3.0.")


main(sys.argv[1])
