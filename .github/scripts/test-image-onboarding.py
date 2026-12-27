"""Exercise the onboarding and sign-in forms against the candidate image."""

from contextlib import closing
from hashlib import sha256
from html.parser import HTMLParser
from http.client import HTTPConnection
from http.cookiejar import CookieJar
from io import BytesIO
from ipaddress import ip_network
import json
import os
import re
import ssl
import subprocess
import sys
import tarfile
import time
from urllib.error import HTTPError
from urllib.parse import urlencode, urljoin, urlsplit
from urllib.request import (
    HTTPCookieProcessor,
    HTTPRedirectHandler,
    HTTPSHandler,
    ProxyHandler,
    Request,
    build_opener,
)


DATA_DIR = "/var/lib/twt-status"
EMAIL = "admin@example.test"
PASSWORD = "example-1234"
ORGANISATION = "Example operations"
CONNECTION_FORM = "/platform/settings/connection"
GETTING_STARTED = "/app/o/default/monitors"
CONSOLE = "/console/"
PROXY_RANGE = "192.0.2.0/24"


def docker(*args, check=True):
    return subprocess.run(
        ["docker", *args], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, check=check, timeout=30
    )


def wait_healthy(container):
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        state = docker(
            "inspect", "--format", "{{.State.Status}} {{.State.Health.Status}}", container
        ).stdout.decode().strip()
        if state == "running healthy":
            return
        if not state.startswith("running "):
            break
        time.sleep(0.25)
    raise AssertionError("The onboarding container did not become healthy")


def published_address(container, port):
    address = docker("port", container, f"{port}/tcp").stdout.decode().strip()
    assert re.fullmatch(r"127\.0\.0\.1:[0-9]+", address), f"Expected a loopback-only port for {port}"
    return address


def read_volume_file(container, filename):
    result = docker("cp", f"{container}:{DATA_DIR}/{filename}", "-")
    with tarfile.open(fileobj=BytesIO(result.stdout), mode="r:") as archive:
        members = archive.getmembers()
        assert len(members) == 1 and members[0].isfile(), "Expected one regular file from the volume"
        return members[0], archive.extractfile(members[0]).read()


def startup_fields(container):
    events = {}
    for line in docker("logs", container).stdout.splitlines():
        try:
            fields = json.loads(line).get("fields", {})
        except (json.JSONDecodeError, UnicodeDecodeError):
            continue
        if fields.get("event") in ("setup_code", "setup_certificate"):
            events.setdefault(fields["event"], []).append(fields)
    return events


class Forms(HTMLParser):
    def __init__(self, data):
        super().__init__()
        self.lang = None
        self.links = []
        self.forms = {}
        self.id_text = {}
        self.disabled = set()
        self.current = None
        self.textarea = None
        self.text_element = None
        self.feed(data.decode())
        self.close()

    def handle_starttag(self, tag, attributes):
        attrs = dict(attributes)
        if "id" in attrs and "disabled" in attrs:
            self.disabled.add(attrs["id"])
        if tag == "html":
            self.lang = attrs.get("lang")
        if tag == "a" and "href" in attrs:
            self.links.append(attrs["href"])
        if tag == "form" and attrs.get("method", "get").lower() == "post":
            self.current = {}
            self.forms[attrs["action"]] = self.current
        if tag == "input" and self.current is not None and "name" in attrs:
            self.current[attrs["name"]] = attrs.get("value", "")
        if tag == "textarea" and self.current is not None and "name" in attrs:
            self.textarea = attrs["name"]
            self.current[self.textarea] = ""
        if tag in ("p", "small") and "id" in attrs:
            self.text_element = (tag, attrs["id"])
            self.id_text[attrs["id"]] = ""

    def handle_data(self, data):
        if self.textarea is not None:
            self.current[self.textarea] += data
        if self.text_element is not None:
            self.id_text[self.text_element[1]] += data

    def handle_endtag(self, tag):
        if tag == "form":
            self.current = None
        if tag == "textarea":
            self.textarea = None
        if self.text_element is not None and tag == self.text_element[0]:
            self.text_element = None


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


class ForwardedHTTPSHandler(HTTPSHandler):
    """Deliver the browser request to the backend as a TLS-terminating proxy would."""

    def __init__(self, backend):
        super().__init__()
        self.backend = backend

    def https_open(self, request):
        request.add_unredirected_header("Host", request.host)
        request.add_unredirected_header("X-Forwarded-Proto", "https")
        return self.do_open(self.connection, request)

    def connection(self, _host, timeout):
        return HTTPConnection(self.backend, timeout=timeout)


class Browser:
    def __init__(self, origin, transport, language):
        self.origin = origin
        self.language = language
        self.cookies = CookieJar()
        self.opener = build_opener(
            ProxyHandler({}), transport, HTTPCookieProcessor(self.cookies), NoRedirect()
        )

    def request(self, path, status=200, data=None):
        target = urljoin(self.origin, path)
        url = urlsplit(target)
        assert f"{url.scheme}://{url.netloc}" == self.origin, "Unexpected test destination"
        headers = {"Accept-Language": self.language}
        payload = None
        if data is not None:
            headers["Origin"] = self.origin
            headers["Content-Type"] = "application/x-www-form-urlencoded"
            payload = urlencode(data).encode()
        try:
            response = self.opener.open(Request(target, data=payload, headers=headers), timeout=10)
        except HTTPError as error:
            response = error
        with response:
            assert response.status == status, f"Expected HTTP {status} at {url.path}, got {response.status}"
            return response.headers, response.read()

    def step(self, step, intent="continue", status=303, **values):
        page = Forms(self.request("/setup")[1])
        fields = page.forms["/setup"]
        assert fields["step"] == step, f"Expected setup step {step}, got {fields['step']}"
        assert page.lang == "fr", f"The wizard lost its selected language at step {step}"
        data = {"csrf_token": fields["csrf_token"], "step": fields["step"], "intent": intent, **values}
        headers, body = self.request("/setup", data=data, status=status)
        if status == 303:
            assert headers["Location"] == "/setup"
        return Forms(body)

    def server_details(self, email=EMAIL, organisation=ORGANISATION):
        self.step("account", email=email, password=PASSWORD, time_zone="Europe/Paris")
        self.step("organisation", organisation=organisation)

    def sign_in(self, destination):
        form = Forms(self.request(destination)[1]).forms["/app/sign-in"]
        headers, _ = self.request("/app/sign-in", status=303, data={
            "csrf_token": form["csrf_token"], "email": EMAIL, "password": PASSWORD,
        })
        assert headers["Location"] == "/app/organisations"
        assert any(cookie.name == "__Host-sp_session" and cookie.secure for cookie in self.cookies)
        organisations = self.request(headers["Location"])[1]
        assert ORGANISATION.encode() in organisations and Forms(organisations).lang == "fr"
        account = json.loads(self.request("/api/v1/account")[1])
        assert (account["email"], account["locale"], account["time_zone"]) == (EMAIL, "fr", "Europe/Paris")

    def connection_settings(self):
        settings = Forms(self.request("/platform/settings")[1])
        source = settings.id_text["platform-public-url-source"].strip()
        assert source == "Source · Base de la plateforme"
        form = settings.forms[CONNECTION_FORM]
        assert form["public_url"].rstrip("/") == self.origin
        return form

    def getting_started(self):
        dashboard = self.request(GETTING_STARTED)[1]
        assert b'id="getting-started"' in dashboard and b"Premiers pas" in dashboard
        assert b"Installer un collecteur sur une autre machine" in dashboard
        links = Forms(dashboard).links
        for path in ("/monitors/new", "/pages", "/notifications", "/collectors"):
            assert any(link.startswith(f"/app/o/default{path}") for link in links), f"Missing checklist link to {path}"

        version = os.environ.get("TWT_STATUS_EXPECTED_VERSION")
        if version:
            path = "/app/platform/updates"
            assert path in links
            updates = self.request(path)[1]
            assert f"<code>{version}</code>".encode() in updates, "Updates shows an unexpected installed version"


def main(container):
    wait_healthy(container)
    address = published_address(container, 8788)
    localhost = f"https://localhost:{address.split(':')[1]}"
    backend = published_address(container, 8787)
    proxy_host = "status.example.test"
    origin = f"https://{proxy_host}:9443"
    with closing(HTTPConnection(backend, timeout=10)) as connection:
        connection.request("GET", "/setup", headers={"Host": proxy_host})
        response = connection.getresponse()
        assert response.status == 403
        refusal = response.read()
        assert f"https://{proxy_host}".encode() in refusal and b"8787" in refusal
        assert b"8788" not in refusal and f"https://{proxy_host}/setup".encode() not in refusal

    events = startup_fields(container)
    assert len(events.get("setup_code", [])) == 1, "Expected one first-start code in the container logs"
    code = events["setup_code"][0]["code"]
    plain = docker("logs", container).stdout.splitlines()
    assert f"Code de démarrage : {code}".encode() in plain, "Expected the first-start code on its own line"
    metadata, contents = read_volume_file(container, "setup.code")
    assert (metadata.uid, metadata.gid, metadata.mode) == (65532, 65532, 0o600)
    assert re.fullmatch(r"[A-Za-z0-9_-]{32}", code) and contents.decode().strip() == code

    certificate = read_volume_file(container, "setup-cert.pem")[1].decode()
    fingerprint = sha256(ssl.PEM_cert_to_DER_cert(certificate)).digest().hex(":").upper()
    assert events["setup_certificate"][0]["sha256"] == fingerprint, "The presented certificate must match the logged fingerprint"
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    tls.load_verify_locations(cadata=certificate)

    first = Browser(localhost, HTTPSHandler(context=tls), "fr-FR,fr;q=0.9")
    assert first.request("/", status=303)[0]["Location"] == CONSOLE
    assert b'<div id="root">' in first.request(CONSOLE)[1]
    first.step("code", lang="fr", code=code)
    first.step("role", role="server")
    first.server_details(email="discarded@example.test", organisation="Discarded organisation")
    review_form = Forms(first.request("/setup")[1]).forms["/setup"]
    assert review_form["step"] == "review"

    browser = Browser(origin, ForwardedHTTPSHandler(backend), "fr-FR,fr;q=0.9")
    resume = browser.request("/setup")[1]
    assert b'data-setup-step="resume"' in resume and Forms(resume).forms["/setup"]["code"] == ""
    retry = browser.step("code", status=403, code="invalid-setup-code")
    assert retry.forms["/setup"]["code"] == ""
    assert Forms(first.request("/setup")[1]).forms["/setup"]["step"] == "review"

    browser.step("code", code=code)
    stale_form = {"csrf_token": review_form["csrf_token"], "step": "review", "intent": "restart"}
    stale = first.request("/setup", status=403, data=stale_form)[1]
    assert b'data-setup-step="resume"' in stale
    resumed_review = browser.request("/setup")[1]
    assert Forms(resumed_review).forms["/setup"]["step"] == "review"
    assert b"discarded@example.test" in resumed_review and b"Discarded organisation" in resumed_review
    assert localhost.encode() in resumed_review and PASSWORD.encode() not in resumed_review
    assert read_volume_file(container, "setup.code")[1].decode().strip() == code

    first.step("code", code=code)
    assert b'data-setup-step="resume"' in browser.request("/setup")[1]
    assert Forms(first.request("/setup")[1]).forms["/setup"]["step"] == "review"
    docker("restart", "--time", "10", container)
    wait_healthy(container)
    browser = Browser(origin, ForwardedHTTPSHandler(published_address(container, 8787)), "fr-FR,fr;q=0.9")
    assert browser.request("/operations/overview", status=303)[0]["Location"] == CONSOLE
    assert json.loads(browser.request("/api/v1/account", status=503)[1])["code"] == "setup_required"
    assert json.loads(browser.request("/healthz")[1])["database"] == "ok"
    codes = startup_fields(container).get("setup_code", [])
    assert len(codes) == 2, "Restarting the container must write one new setup code to the logs"
    fresh_code = codes[-1]["code"]
    assert fresh_code != code and read_volume_file(container, "setup.code")[1].decode().strip() == fresh_code
    browser.step("code", status=403, lang="fr", code=code)
    browser.step("code", lang="fr", code=fresh_code)
    browser.step("role", role="server")
    account = Forms(browser.request("/setup")[1]).forms["/setup"]
    assert account["email"] == "", "The old draft must be cleared"
    browser.server_details()
    review = Forms(browser.request("/setup")[1]).forms["/setup"]
    detected = review["trusted_proxies"]
    proxy_network = ip_network(detected)
    assert proxy_network.prefixlen == proxy_network.max_prefixlen
    done = browser.step("review", status=200, trusted_proxies=detected)
    assert f"{origin}{CONSOLE}?lang=fr" in done.links
    assert browser.request("/", status=303)[0]["Location"] == CONSOLE
    browser.sign_in("/app/sign-in")
    browser.getting_started()
    settings = browser.connection_settings()
    assert settings["trusted_proxies"].strip() == detected
    new_origin = "https://admin.example.test"
    _, updated = browser.request(
        CONNECTION_FORM, data={**settings, "trusted_proxies": PROXY_RANGE, "public_url": new_origin}
    )
    assert f"{new_origin}/platform/settings" in Forms(updated).links
    browser = Browser(new_origin, ForwardedHTTPSHandler(published_address(container, 8787)), "fr-FR,fr;q=0.9")
    browser.sign_in("/app/sign-in")
    saved = browser.connection_settings()
    assert saved["trusted_proxies"].strip() == PROXY_RANGE
    assert int(saved["revision"]) > int(settings["revision"])
    missing = docker("cp", f"{container}:{DATA_DIR}/setup.code", "-", check=False)
    assert missing.returncode != 0, "The completed instance still has its setup code file"

    docker("restart", "--time", "10", container)
    wait_healthy(container)
    assert len(startup_fields(container)["setup_code"]) == 2, "The completed instance issued another setup code"
    browser = Browser(new_origin, ForwardedHTTPSHandler(published_address(container, 8787)), "en")
    browser.request("/setup", status=404)
    browser.sign_in("/app/sign-in")
    assert browser.connection_settings()["trusted_proxies"].strip() == PROXY_RANGE
    browser.getting_started()
    print("The image transferred setup between native TLS and the HTTP backend using the same code. Sign-in, settings and Getting started survived a restart.")


def check_environment(container, configured_proxies):
    wait_healthy(container)
    backend = published_address(container, 8787)
    browser = Browser("https://status.example.test", ForwardedHTTPSHandler(backend), "fr-FR,fr;q=0.9")
    code = startup_fields(container)["setup_code"][0]["code"]
    assert browser.request("/", status=303)[0]["Location"] == "/setup"
    browser.step("code", lang="fr", code=code)
    browser.step("role", role="server")
    browser.server_details()

    _, review = browser.request("/setup")
    networks = ", ".join(str(ip_network(value)) for value in configured_proxies.split(","))
    assert networks.encode() in review
    assert "trusted_proxies" not in Forms(review).forms["/setup"]
    browser.step("review", status=200)
    assert browser.request("/", status=303)[0]["Location"] == "/app"
    browser.request(CONSOLE, status=404)
    browser.sign_in("/app/sign-in")

    settings = Forms(browser.request("/platform/settings")[1])
    assert "TWT_STATUS_TRUSTED_PROXIES" in settings.id_text["platform-trusted-proxies-source"]
    assert "platform-trusted-proxies" in settings.disabled
    assert settings.forms[CONNECTION_FORM]["trusted_proxies"].strip() == networks
    print("The image applied TWT_STATUS_TRUSTED_PROXIES during setup and reported its source in Platform settings. Without the console, the previous administration answers at the home page.")


if __name__ == "__main__":
    container, configured_proxies = sys.argv[1:]
    if configured_proxies:
        check_environment(container, configured_proxies)
    else:
        main(container)
