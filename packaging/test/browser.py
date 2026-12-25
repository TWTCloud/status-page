"""Use the installed server as a browser on the machine would, over its own HTTPS."""

from http.cookiejar import LWPCookieJar
from pathlib import Path
import runpy
import ssl
import sys
from urllib.request import HTTPSHandler

onboarding = runpy.run_path("/source/.github/scripts/test-image-onboarding.py")
DATA = Path("/var/lib/status-page")
ORIGIN = "https://localhost:8788"


def browser():
    context = ssl.create_default_context(cadata=(DATA / "setup-cert.pem").read_text())
    return onboarding["Browser"](ORIGIN, HTTPSHandler(context=context), "fr-FR,fr;q=0.9")


def setup():
    visitor = browser()
    visitor.step("code", lang="fr", code=(DATA / "setup.code").read_text().strip())
    visitor.step("role", role="server")
    visitor.server_details()
    review = onboarding["Forms"](visitor.request("/setup")[1]).forms["/setup"]
    visitor.step("review", status=200, trusted_proxies=review.get("trusted_proxies", ""))
    visitor.sign_in("/app/sign-in?lang=fr")


def signed_in(version):
    visitor = browser()
    visitor.request("/setup", status=404)
    visitor.sign_in("/app/sign-in")
    page = visitor.request("/app/platform/updates")[1]
    assert f"<code>{version}</code>".encode() in page, "Updates shows an unexpected installed version"


if __name__ == "__main__":
    {"setup": setup, "signed-in": signed_in}[sys.argv[1]](*sys.argv[2:])
