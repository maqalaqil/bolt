"""Offline contract checks for the application readiness probe."""

from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from pathlib import Path
import subprocess
import sys
import threading
import unittest


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        self.server.requests.append((self.path, self.headers["Host"]))
        code, body = self.server.replies.pop(0)
        self.send_response(code)
        self.send_header("Content-Type", "application/problem+json" if code == 502 else "application/json")
        if code == 302:
            self.send_header("Location", "/different")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


class Readiness(unittest.TestCase):
    def check(self, replies, *extra, code=0):
        with HTTPServer(("127.0.0.1", 0), Handler) as server:
            server.requests = []
            server.replies = list(replies)
            thread = threading.Thread(target=server.serve_forever, args=(0.01,))
            thread.start()
            try:
                run = subprocess.run(
                    [sys.executable, str(Path(__file__).with_name("check-readiness.py")),
                     "--port", str(server.server_port), "--host", "preview.test",
                     "--path", "/items/1", "--expect", '{"id":1}',
                     "--interval", "0", "--attempts", str(len(replies)), *extra],
                    text=True, capture_output=True, timeout=10,
                )
            finally:
                server.shutdown()
                thread.join()
        self.assertEqual(run.returncode, code, run.stderr)
        self.assertNotIn("private response", run.stdout + run.stderr)
        report = json.loads(run.stdout)
        self.assertEqual(server.requests, [("/items/1", "preview.test")] * len(report["attempts"]))
        return report

    def test_first_success_stops_early(self):
        report = self.check([(200, b'{"id":1,"note":"private response"}'), (502, b"")])
        self.assertTrue(report["first_ready"])
        self.assertEqual(len(report["attempts"]), 1)

    def test_recovery_keeps_initial_failure(self):
        replies = [(502, b"private response"), (200, b'{"id":1}')]
        for flags, code in [([], 1), (["--allow-recovery"], 0)]:
            report = self.check(replies, *flags, code=code)
            self.assertFalse(report["first_ready"])
            self.assertTrue(report["ready"])
            self.assertEqual([a["status"] for a in report["attempts"]], [502, 200])
            self.assertEqual(report["attempts"][0]["outcome"], "problem_json")

    def test_http_success_with_wrong_body_fails(self):
        replies = [(200, b"private response"), (200, b'{"id":true}'), (200, b'{"id":2}')]
        report = self.check(replies, "--allow-recovery", code=1)
        self.assertFalse(report["ready"])
        self.assertEqual([a["outcome"] for a in report["attempts"]],
                         ["invalid_json", "unexpected_json", "unexpected_json"])

    def test_oversized_payload_is_never_ready(self):
        body = b'{"id":1}' + b" " * (256 * 1024)
        report = self.check([(200, body)], code=1)
        self.assertEqual(report["attempts"][0]["outcome"], "too_large")

    def test_redirect_does_not_change_target(self):
        report = self.check([(302, b"")], code=1)
        self.assertEqual(report["attempts"][0]["status"], 302)

    def test_reject_wrong_inputs(self):
        for options in [["--host", "bad\nAnother: value"], ["--path", "//example.test/"],
                        ["--attempts", "0"], ["--timeout", "nan"], ["--expect", "{}"]]:
            run = subprocess.run(
                [sys.executable, str(Path(__file__).with_name("check-readiness.py")),
                 "--port", "8080", "--path", "/items/1", "--expect", '{"id":1}', *options],
                capture_output=True, timeout=5,
            )
            self.assertEqual(run.returncode, 2, options)


if __name__ == "__main__":
    unittest.main()
