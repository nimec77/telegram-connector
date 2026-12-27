"""Offline consumer contract check. All traffic stays on one ephemeral loopback port."""

import http.client
import json
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
import secrets
import threading
import time
import unittest

FIXTURES = json.loads(Path(__file__).with_name("contract.json").read_text(encoding="utf-8"))
ROUTE = "/v1/group-sends"
HOST = "127.0.0.1"


def call(port, method, path, token=None, payload=None):
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    connection = http.client.HTTPConnection(HOST, port, timeout=2)
    try:
        body = json.dumps(payload).encode() if payload else None
        connection.request(method, path, body, headers)
        response = connection.getresponse()
        if response.headers.get("Cache-Control") != "no-store":
            raise ValueError("unexpected cache policy")
        return response.status, response.headers, json.loads(response.read())
    finally:
        connection.close()


def submit(port, verified_id):
    _, _, token = call(port, "POST", "/fixture/token")
    bearer = token["access_token"]
    status, _, context = call(port, "GET", ROUTE + "/context", bearer)
    draft = FIXTURES["reply"]
    if (status != 200 or context["telegram_user_id"] != verified_id
            or context["generation"] != draft["expected_generation"]
            or context["revision"] != draft["expected_revision"]
            or draft["group_ref"] not in context["group_refs"]):
        return "blocked"

    # One confirmed action. A real backend saves this intent before submitting.
    operation = f"{int(time.time())}-{secrets.token_hex(16)}"
    intent = dict(draft, operation_id=operation, expected_telegram_user_id=verified_id)
    # One bounded status check. No automatic replay or fallback sender.
    for method, path, payload in [("POST", ROUTE, intent), ("GET", f"{ROUTE}/{operation}", None)]:
        try:
            status, headers, body = call(port, method, path, bearer, payload)
        except (OSError, http.client.HTTPException, ValueError):
            continue
        if status == 409 and body == {"error": {"code": "conflict"}}:
            return "conflict"
        result = classify(status, body, intent)
        if result != "unresolved":
            return result
        if status == 202 and method == "POST":
            delay = headers.get("Retry-After", "")
            if delay not in {"1", "2"}:
                return "unresolved"  # Defer a longer wait to a later status check.
            time.sleep(int(delay))
    return "unresolved"


def classify(status, body, intent):
    if not isinstance(body, dict) or body.get("operation_id") != intent["operation_id"]:
        return "unresolved"
    if (status == 200 and body.get("delivery") == "sent"
            and body.get("group_ref") == intent["group_ref"]
            and body.get("reply_to_message_id") == intent["reply_to_message_id"]
            and type(body.get("message_id")) is int and body["message_id"] > 0
            and isinstance(body.get("date"), str)):
        return "sent"
    error = body.get("error")
    if not isinstance(error, dict):
        return "unresolved"
    if status == 429 and error.get("delivery") == "not_sent":
        return "not_sent"
    if status == 503 and error.get("delivery") == "unknown":
        return "unknown"
    return "unresolved"


class ConsumerTest(unittest.TestCase):
    def test_outcomes(self):
        for scenario, result, posts, lookups in [
            ("wrong_account", "blocked", 0, 0),
            ("sent", "sent", 1, 0),
            ("lost_response", "sent", 1, 1),
            ("malformed", "sent", 1, 1),
            ("lookup_denied", "unresolved", 1, 1),
            ("pending", "sent", 1, 1),
            ("unknown", "unknown", 1, 0),
            ("not_sent", "not_sent", 1, 0),
            ("conflict", "conflict", 1, 0),
        ]:
            with self.subTest(scenario=scenario):
                with HTTPServer((HOST, 0), Fixture) as server:
                    server.scenario = scenario
                    server.token = secrets.token_urlsafe()
                    server.posts = server.lookups = 0
                    server.operation = None
                    worker = threading.Thread(target=server.serve_forever, args=(0.02,))
                    worker.start()
                    try:
                        verified_id = "100" if scenario == "wrong_account" else "101"
                        self.assertEqual(submit(server.server_port, verified_id), result)
                        self.assertEqual((server.posts, server.lookups), (posts, lookups))
                    finally:
                        server.shutdown()
                        worker.join()


class Fixture(BaseHTTPRequestHandler):
    timeout = 2

    def log_message(self, *args):
        pass

    def reply(self, status, body, headers=None):
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        for key, value in (headers or {"Cache-Control": "no-store"}).items():
            self.send_header(key, value)
        self.end_headers()
        self.wfile.write(json.dumps(body).encode())

    def authorized(self):
        return self.headers.get("Authorization") == f"Bearer {self.server.token}"

    def outcome(self, name):
        response = FIXTURES["responses"][name]
        body = response["body"].copy()
        if "operation_id" in body:
            body["operation_id"] = self.server.operation
        self.reply(response["status"], body, response["headers"])

    def do_POST(self):
        if self.path == "/fixture/token":
            return self.reply(200, {"access_token": self.server.token,
                                    "token_type": "Bearer", "scope": "telegram.group_send"})
        if self.path != ROUTE or not self.authorized():
            return self.reply(403, {})
        self.server.posts += 1
        intent = json.loads(self.rfile.read(min(16384, int(self.headers["Content-Length"]))))
        self.server.operation = intent["operation_id"]
        if intent != dict(FIXTURES["reply"], operation_id=self.server.operation):
            return self.reply(400, {})
        if self.server.scenario in {"lost_response", "lookup_denied"}:
            return  # Close after acceptance, before the first response byte.
        if self.server.scenario == "malformed":
            return self.reply(200, {"operation_id": self.server.operation, "delivery": "sent"})
        self.outcome(self.server.scenario)

    def do_GET(self):
        if not self.authorized():
            return self.reply(403, {})
        if self.path == ROUTE + "/context":
            return self.reply(200, FIXTURES["context"])
        if self.server.operation and self.path == f"{ROUTE}/{self.server.operation}":
            self.server.lookups += 1
            if self.server.scenario == "lookup_denied":
                return self.reply(404, {"error": {"code": "not_found"}})
            return self.outcome("sent")
        self.reply(404, {})


if __name__ == "__main__":
    unittest.main()
