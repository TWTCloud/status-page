"""Use the installed server as a browser on the machine would, over its own HTTPS."""

from http.cookiejar import LWPCookieJar
from pathlib import Path
import runpy
import ssl
import sys
from urllib.request import HTTPSHandler

onboarding = runpy.run_path("/source/.github/scripts/test-image-onboarding.py")
DATA = Path("/var/lib/twt-status")
ORIGIN = "https://localhost:8788"


def browser():
    context = ssl.create_default_context(cadata=(DATA / "setup-cert.pem").read_text())
    return onboarding["Browser"](ORIGIN, HTTPSHandler(context=context), "fr-FR,fr;q=0.9")


def setup():
    visitor = browser()
    console = onboarding["CONSOLE"]
    assert visitor.request("/", status=303)[0]["Location"] == console
    assert b'<div id="root">' in visitor.request(console)[1]
    visitor.step("code", lang="fr", code=(DATA / "setup.code").read_text().strip())
    visitor.step("role", role="server")
    visitor.server_details()
    review = onboarding["Forms"](visitor.request("/setup")[1]).forms["/setup"]
    visitor.step("review", status=200, trusted_proxies=review.get("trusted_proxies", ""))
    visitor.sign_in("/app/sign-in?lang=fr")


def signed_in_browser():
    visitor = browser()
    visitor.request("/setup", status=404)
    visitor.sign_in("/app/sign-in")
    return visitor


def signed_in(version):
    page = signed_in_browser().request("/app/platform/updates")[1]
    assert f"<code>{version}</code>".encode() in page, "Updates shows an unexpected installed version"


def update(package_version):
    """Check, then confirm the offered version, as the two buttons of Updates do."""
    visitor = signed_in_browser()
    forms = onboarding["Forms"](visitor.request("/app/platform/updates")[1]).forms
    check = "/app/platform/updates/check"
    visitor.request(check, status=303, data={"csrf_token": forms[check]["csrf_token"]})
    page = visitor.request("/app/platform/updates?checked=1")[1]
    apply = "/app/platform/updates/apply"
    forms = onboarding["Forms"](page).forms
    assert apply in forms, "Updates does not offer the new package"
    assert forms[apply]["digest"] == package_version, forms[apply]["digest"]
    visitor.request(apply, status=303, data=forms[apply])


def updated():
    page = signed_in_browser().request("/app/platform/updates")[1]
    assert "La mise à jour est terminée.".encode() in page, "Updates does not report the success"


if __name__ == "__main__":
    {"setup": setup, "signed-in": signed_in, "update": update, "updated": updated}[sys.argv[1]](*sys.argv[2:])
