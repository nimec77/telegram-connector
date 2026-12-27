"""Direct-login consumer examples. HTTP stays on one ephemeral loopback port."""

import base64
import hashlib
import hmac
import http.client
import json
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
import secrets
import threading
import time
import unittest
from urllib.parse import parse_qs, urlencode, urlsplit

HERE = Path(__file__).resolve().parent
DATA = json.loads((HERE / "contract.json").read_text(encoding="utf-8"))
SEND = json.loads((HERE.parent / "group-sends/contract.json").read_text(encoding="utf-8"))
HOST = "127.0.0.1"
AUTH = "/v1/telegram/"
GRANT = "/v1/account/group-send-grants/" + DATA["client_id"]
SENDS = "/v1/group-sends"
CALLBACK = DATA["redirect_uri"]


class ConsumerTest(unittest.TestCase):
    def setUp(self):
        self.server = HTTPServer((HOST, 0), Connector)
        self.server.sending = False
        self.server.telegram_self = "101"  # Fake Telegram, independent of the transaction.
        self.server.dispatches = self.server.lookups = self.server.logouts = 0
        self.server.retained = False
        self.server.family = None
        worker = threading.Thread(target=self.server.serve_forever, args=(0.02,))
        worker.start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(worker.join)
        self.addCleanup(self.server.shutdown)
        self.browser = Browser(self.server.server_port)
        self.site = Backend(self.server.server_port)

    def counts(self, sends, lookups, logouts):
        server = self.server
        self.assertEqual((server.dispatches, server.lookups, server.logouts),
                         (sends, lookups, logouts))
        print(f"{self._testMethodName}: simulated Telegram sends={sends}, "
              f"status lookups={lookups}, simulated remote logouts={logouts}")

    def test_signed_out_browser(self):
        self.browser.login(self.site.begin())
        callback = self.browser.decide(True)
        other_session = Backend(self.server.server_port)
        other_session.begin()
        for site, uri in [(self.site, CALLBACK), (other_session, callback)]:
            with self.assertRaises(ValueError):
                site.finish(uri)
        code = fields(urlsplit(callback).query)["code"]
        proof = dict(grant_type="authorization_code", code=code, redirect_uri=CALLBACK,
                     code_verifier=self.site.pending[1])
        with self.assertRaises(PermissionError):
            self.site.post("token", dict(proof, code_verifier=opaque()))
        self.assertEqual(self.site.finish(callback), DATA["identity_result"])
        with self.assertRaises(PermissionError):
            self.site.post("token", proof)
        self.assertEqual(self.site.user, "101")
        with self.assertRaises(ValueError):
            self.site.finish(callback)
        self.assertIsNone(self.server.family)
        self.assertFalse(self.server.retained)
        self.counts(0, 0, 1)

    def test_connect_while_disabled(self):
        self.site.user = "101"
        self.browser.login(self.site.begin())
        self.assertEqual(self.site.finish(self.browser.decide(True)), DATA["identity_result"])
        with self.assertRaises(PermissionError):
            self.site.begin(writer=True)
        self.assertIsNone(self.server.family)
        self.counts(0, 0, 1)

    def test_denial(self):
        self.browser.login(self.site.begin())
        self.assertIsNone(self.site.finish(self.browser.decide(False)))
        self.assertIsNone(self.site.user)
        self.counts(0, 0, 1)

    def test_mismatch(self):
        self.site.user = "101"
        self.server.telegram_self = "102"
        with self.assertRaises(PermissionError):
            self.browser.login(self.site.begin())
        self.assertEqual(self.site.user, "101")
        self.assertFalse(self.server.retained)
        self.counts(0, 0, 1)

    def consent(self):
        self.site.user = "101"
        self.server.sending = True
        self.browser.login(self.site.begin(writer=True))
        self.browser.act("POST", AUTH + "retain", {"replace": False})
        issued = self.site.finish(self.browser.decide(True, DATA["grant"]))
        self.assertEqual({k: v for k, v in issued.items()
                          if k not in ("access_token", "refresh_token")}, DATA["writer_result"])
        return issued

    def test_consent_rotation_lost_reply_and_revocation(self):
        issued = self.consent()
        rotated = self.site.rotate(issued["refresh_token"])
        self.assertTrue(issued["refresh_token"] != rotated["refresh_token"])
        self.assertTrue(issued["access_token"] != rotated["access_token"])
        self.assertFalse(self.site.authorized(issued))
        with self.assertRaises(PermissionError):
            self.site.send_confirmed_reply(rotated, "102")  # Other verified Mini App account.
        receipt = self.site.send_confirmed_reply(rotated, self.site.user)
        self.assertTrue(recognized(receipt, SEND["observer"], self.site.user))
        self.assertFalse(recognized(receipt, SEND["observer"], "102"))
        self.browser.act("PUT", GRANT, dict(DATA["grant"], expected_revision=1, group_refs=[]))
        self.assertFalse(self.site.authorized(rotated))
        self.assertTrue(self.server.retained)
        self.browser.act("DELETE", "/v1/account/link")
        self.assertFalse(self.server.retained)
        self.counts(1, 1, 1)

    def test_replay_revokes_family(self):
        issued = self.consent()
        rotated = self.site.rotate(issued["refresh_token"])
        with self.assertRaises(PermissionError):
            self.site.rotate(issued["refresh_token"])
        self.assertFalse(self.site.authorized(rotated))
        self.counts(0, 0, 0)

    def test_disconnect_keeps_telegram_session(self):
        issued = self.consent()
        rotated = self.site.rotate(issued["refresh_token"])
        for _ in range(2):
            self.site.disconnect(issued["refresh_token"])
        self.assertFalse(self.site.authorized(rotated))
        self.assertTrue(self.server.retained)
        self.counts(0, 0, 0)


def opaque():
    return secrets.token_urlsafe(32)


def challenge(value):
    digest = hashlib.sha256(value.encode("ascii")).digest()
    return base64.urlsafe_b64encode(digest).rstrip(b"=").decode("ascii")


# Fixture provisioning replaces the private client registry and the site's secret store.
BASIC = "Basic " + base64.b64encode(f"{DATA['client_id']}:{opaque()}".encode()).decode()


def fields(encoded):
    values = parse_qs(encoded, strict_parsing=True, keep_blank_values=True, max_num_fields=8)
    if any(len(v) != 1 or not v[0] for v in values.values()):
        raise ValueError("ambiguous request")
    return {k: v[0] for k, v in values.items()}


def call(port, method, path, headers, body=None, form=False):
    connection = http.client.HTTPConnection(HOST, port, timeout=2)
    try:
        if body is not None:
            headers["Content-Type"] = ("application/x-www-form-urlencoded" if form
                                       else "application/json")
            body = urlencode(body) if form else json.dumps(body).encode()
        connection.request(method, path, body, headers)
        response = connection.getresponse()
        if response.headers.get("Cache-Control") != "no-store":
            raise ValueError("unexpected cache policy")
        if response.status >= 400:
            raise PermissionError(response.status)
        return response.headers, json.loads(response.read() or b"{}")
    finally:
        connection.close()


class Backend:
    """One site's server-side browser session, anonymous until successful sign-in."""

    def __init__(self, port):
        self.port = port
        self.user = self.pending = None

    def post(self, route, data):
        return call(self.port, "POST", AUTH + route, {"Authorization": BASIC}, data,
                    form=route != "transactions")[1]

    def begin(self, writer=False):
        verifier, state = opaque(), opaque()
        scope = "identity telegram.group_send" if writer else "identity"
        request = dict(purpose="sign_in", scope=scope, redirect_uri=CALLBACK, state=state,
                       code_challenge=challenge(verifier), code_challenge_method="S256")
        if self.user is not None:
            request.update(purpose="connect", expected_telegram_user_id=self.user)
        result = self.post("transactions", request)
        self.pending = (state, verifier, self.user, writer, time.monotonic() + 300)
        return result["authorization_url"]

    def finish(self, uri):
        url = urlsplit(uri)
        args = fields(url.query)
        if url.fragment or url._replace(query="").geturl() != CALLBACK or not self.pending:
            raise ValueError("wrong callback")
        state, verifier, user, writer, deadline = self.pending
        if (not hmac.compare_digest(args.get("state", ""), state)
                or user != self.user or time.monotonic() >= deadline):
            raise ValueError("wrong browser or expired transaction")
        self.pending = None
        if args == {"state": state, "error": "access_denied"}:
            return None
        if set(args) != {"state", "code"}:
            raise ValueError("invalid decision")
        result = self.post("token", dict(grant_type="authorization_code", code=args["code"],
                                         redirect_uri=CALLBACK, code_verifier=verifier))
        verified = result["telegram_user_id"]
        if (not verified.isascii() or not verified.isdecimal() or verified.startswith("0")
                or (user is not None and user != verified)):
            raise ValueError("wrong identity")
        if writer:
            if user is None or result["scope"] != "telegram.group_send":
                raise ValueError("writer is separate from sign-in")
        elif result["scope"] == "identity":
            self.user = verified
        else:
            raise ValueError("unexpected scope")
        return result  # Server-side only.

    def rotate(self, refresh):
        return self.post("token", dict(grant_type="refresh_token", refresh_token=refresh))

    def disconnect(self, refresh):
        self.post("revoke", {"token": refresh})

    def writer(self, credentials, method, path, body=None):
        headers = {"Authorization": "Bearer " + credentials["access_token"]}
        return call(self.port, method, path, headers, body)[1]

    def authorized(self, credentials):
        try:
            self.writer(credentials, "GET", SENDS + "/context")
            return True
        except PermissionError:
            return False

    def send_confirmed_reply(self, credentials, verified_login_id):
        # The site has verified the web session or Mini App launch and shown the exact draft.
        context = self.writer(credentials, "GET", SENDS + "/context")
        draft = SEND["reply"]
        if (self.user != verified_login_id or context["telegram_user_id"] != verified_login_id
                or context["generation"] != credentials["generation"]
                or context["revision"] != credentials["revision"]
                or draft["group_ref"] not in context["group_refs"]):
            raise PermissionError("stale connection")
        operation = f"{int(time.time())}-{secrets.token_hex(16)}"
        intent = dict(draft, operation_id=operation, expected_generation=context["generation"],
                      expected_revision=context["revision"], expected_telegram_user_id=self.user)
        # Persist this intent before POST in a real backend. Only a status GET follows loss.
        try:
            result = self.writer(credentials, "POST", SENDS, intent)
        except http.client.RemoteDisconnected:
            result = self.writer(credentials, "GET", SENDS + "/" + operation)
        if (result.get("delivery") != "sent" or result.get("operation_id") != operation
                or result.get("group_ref") != intent["group_ref"]
                or result.get("reply_to_message_id") != intent["reply_to_message_id"]):
            raise ValueError("unresolved delivery")
        return result


def recognized(receipt, observed, verified_id):
    change = observed["change"]
    return (receipt["group_ref"] == observed["group_ref"]
            and str(receipt["message_id"]) == change["message_id"]
            and change["author"]["kind"] == "user"
            and change["author"]["user_id"] == verified_id
            and change["reply_kind"] == "local"
            and str(receipt["reply_to_message_id"]) == change["reply_to_message_id"])


class Browser:
    """Simulates just the connector's first-party page. Never receives backend tokens."""

    def __init__(self, port):
        self.port = port
        self.cookie = self.csrf = None

    def act(self, method, path, body=None):
        headers = {"Sec-Fetch-Site": "same-origin"}
        if self.cookie:
            headers["Cookie"] = self.cookie
        if method != "GET":
            headers.update({"Origin": DATA["origin"], "X-CSRF-Token": self.csrf})
        response, result = call(self.port, method, path, headers, body)
        if "Set-Cookie" in response:
            self.cookie = response["Set-Cookie"].split(";", 1)[0]
        self.csrf = result.get("csrf_token", self.csrf)
        return result

    def login(self, url):
        if not url.startswith(DATA["origin"] + "/auth/telegram/start?"):
            raise ValueError("wrong connector")
        self.act("GET", url[len(DATA["origin"]):])
        start = self.act("GET", AUTH + "login")
        if start["step"] != "ready" or start["app"] != DATA["app"]:
            raise ValueError("wrong app")
        self.act("POST", AUTH + "login", {"method": "qr"})
        if self.act("GET", AUTH + "login")["step"] != "verified":
            raise ValueError("no Telegram proof")

    def decide(self, approve, grant=None):
        body = {"approve": approve}
        if grant is not None:
            body["grant"] = grant
        return self.act("POST", AUTH + "decision", body)["redirect_uri"]


class Connector(BaseHTTPRequestHandler):
    """One simulated Telegram account and one backend registration per example."""

    timeout = 2

    def log_message(self, *args):
        pass  # Suppress request targets, including start references.

    def reply(self, status, body=None, **headers):
        self.send_response(status)
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Type", "application/json")
        for key, value in headers.items():
            self.send_header(key, value)
        self.end_headers()
        if body is not None:
            self.wfile.write(json.dumps(body).encode())

    def browser_step(self, step, **extra):
        s = self.server
        s.step = step
        name = "owner" if step == "verified" else "attempt"
        s.cookie, s.csrf = f"__Host-direct_{name}={opaque()}", opaque()
        self.reply(200, dict(step=step, csrf_token=s.csrf, app=DATA["app"],
                             scope=s.request["scope"], **extra),
                   **{"Set-Cookie": s.cookie + "; Path=/; Secure; HttpOnly; SameSite=Lax"})

    def handle_request(self):
        s = self.server
        method = self.command
        raw = self.rfile.read(min(int(self.headers.get("Content-Length", 0)), 16384))
        if self.path in (AUTH + "transactions", AUTH + "token", AUTH + "revoke"):
            if method != "POST" or self.headers.get_all("Authorization") != [BASIC]:
                return self.reply(401)
            if self.path == AUTH + "transactions":
                return self.begin(json.loads(raw))
            return self.exchange(fields(raw.decode("ascii")))
        if self.path.startswith(SENDS):
            return self.writer(raw)
        if method == "GET" and self.path.startswith("/auth/telegram/start?"):
            if (fields(urlsplit(self.path).query) != {"request": s.reference}
                    or time.monotonic() >= s.expires):
                return self.reply(404)
            s.reference = None
            s.cookie, s.csrf, s.step = "__Host-direct_attempt=" + opaque(), opaque(), "ready"
            return self.reply(303, Location="/account",
                              **{"Set-Cookie": s.cookie + "; Path=/; Secure; HttpOnly; SameSite=Lax"})
        if self.headers.get("Cookie") != s.cookie or time.monotonic() >= s.expires:
            return self.reply(401)
        if method != "GET" and (self.headers.get("Origin") != DATA["origin"]
                                or self.headers.get("X-CSRF-Token") != s.csrf):
            return self.reply(403)
        body = json.loads(raw) if raw else {}
        if self.path == AUTH + "login":
            if method == "GET" and s.step == "ready":
                return self.reply(200, dict(step=s.step, csrf_token=s.csrf, app=DATA["app"],
                                            scope=s.request["scope"]))
            if method == "POST" and s.step == "ready" and body == {"method": "qr"}:
                return self.browser_step("qr")
            if method == "GET" and s.step == "qr":
                if s.request.get("expected_telegram_user_id", s.telegram_self) != s.telegram_self:
                    s.logouts += 1
                    s.step = "cancelled"
                    return self.reply(403)
                return self.browser_step("verified", telegram_user_id=s.telegram_self, retained=False)
        if s.step != "verified":
            return self.reply(401)
        if method == "POST" and self.path == AUTH + "retain" and body == {"replace": False}:
            s.retained = True
            return self.reply(200, {"generation": DATA["grant"]["generation"]})
        if method == "POST" and self.path == AUTH + "decision":
            if not s.retained:
                s.logouts += 1
            if not body["approve"]:
                result = {"error": "access_denied"}
            else:
                writer = s.request["scope"] == DATA["writer"]["scope"]
                if writer and (not s.retained or body.get("grant") != DATA["grant"]):
                    return self.reply(403)
                code = opaque()
                s.code = challenge(code)
                s.code_expiry = time.monotonic() + 60
                s.challenge, s.writer_code = s.request["code_challenge"], writer
                result = {"code": code}
            result.update(state=s.request.pop("state"))
            return self.reply(200, {"redirect_uri": CALLBACK + "?" + urlencode(result)})
        if (method == "PUT" and self.path == GRANT
                and body == dict(DATA["grant"], expected_revision=1, group_refs=[])):
            s.family = None
            return self.reply(200, dict(generation=body["generation"], revision=2, group_refs=[]))
        if method == "DELETE" and self.path == "/v1/account/link":
            s.retained, s.family = False, None
            s.logouts += 1
            return self.reply(200, {"state": "revocation_pending"})
        self.reply(404)

    do_GET = do_POST = do_PUT = do_DELETE = handle_request

    def begin(self, payload):
        s = self.server
        if (payload.get("redirect_uri") != CALLBACK or payload.get("code_challenge_method") != "S256"
                or not payload.get("state") or not payload.get("code_challenge")):
            return self.reply(400)
        request = {k: v for k, v in payload.items()
                   if k not in ("state", "code_challenge", "code_challenge_method", "redirect_uri")}
        if request not in [DATA[key] for key in ("sign_in", "connect", "writer")]:
            return self.reply(400)
        if not s.sending and request == DATA["writer"]:
            return self.reply(403)
        s.request, s.reference, s.expires = payload, opaque(), time.monotonic() + 300
        url = DATA["origin"] + "/auth/telegram/start?request=" + s.reference
        self.reply(201, dict(authorization_url=url, expires_in=300))

    def exchange(self, body):
        s = self.server
        if self.path == AUTH + "revoke":
            token = challenge(body["token"])
            if s.family and (token in s.family or token in s.spent or token in s.old_access):
                s.family = None
            return self.reply(204)
        if body["grant_type"] == "authorization_code":
            if (challenge(body["code"]) != s.code or body.get("redirect_uri") != CALLBACK
                    or time.monotonic() >= s.code_expiry
                    or challenge(body["code_verifier"]) != s.challenge):
                return self.reply(401)
            s.code = None
            if not s.writer_code:
                return self.reply(200, DATA["identity_result"])
            s.spent, s.old_access = set(), set()
        elif body["grant_type"] == "refresh_token":
            proof = challenge(body["refresh_token"])
            if s.family and proof in s.spent:
                s.family = None
            if not s.family or proof != s.family[1]:
                return self.reply(401)
            s.spent.add(proof)
            s.old_access.add(s.family[0])
        else:
            return self.reply(400)
        if not (s.retained and s.sending):
            return self.reply(403)
        access, refresh = opaque(), opaque()
        s.family = (challenge(access), challenge(refresh))
        self.reply(200, dict(DATA["writer_result"], access_token=access, refresh_token=refresh))

    def writer(self, raw):
        s = self.server
        auth = self.headers.get("Authorization", "")
        if (not s.family or not auth.startswith("Bearer ") or "Cookie" in self.headers
                or challenge(auth[7:]) != s.family[0]):
            return self.reply(401)
        context = {key: DATA["writer_result"][key]
                   for key in ("generation", "revision", "group_refs", "telegram_user_id")}
        if self.command == "GET" and self.path == SENDS + "/context":
            return self.reply(200, context)
        if self.command == "POST" and self.path == SENDS:
            draft = json.loads(raw)
            if draft != dict(SEND["reply"], operation_id=draft["operation_id"],
                             expected_revision=context["revision"],
                             expected_generation=context["generation"]):
                return self.reply(409)
            s.dispatches += 1
            s.receipt = dict(SEND["responses"]["sent"]["body"], operation_id=draft["operation_id"])
            return  # Close the socket after simulated submission, before replying.
        if self.command == "GET" and self.path == SENDS + "/" + s.receipt["operation_id"]:
            s.lookups += 1
            return self.reply(200, s.receipt)
        self.reply(404)


if __name__ == "__main__":
    unittest.main()
