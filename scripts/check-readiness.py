"""Check a local application route after its service or pods report ready."""

import argparse
from http.client import HTTPConnection, HTTPException
import json
import re
import socket
import threading
import time


def interrupt(sock):
    # A socket timeout applies to each read. Bound slow headers and bodies
    # across reads too, including responses that close the connection.
    try:
        sock.shutdown(socket.SHUT_RDWR)
    except OSError:
        pass  # The peer may already have closed the socket.


def probe(args):
    # Use loopback directly, including for name-based ingress. Never follow a
    # redirect, read proxy settings or copy response bodies into the report.
    conn = HTTPConnection("127.0.0.1", args.port, timeout=args.timeout)
    result = {"status": None, "outcome": "transport_error"}
    phase = "connect"
    timer = response = None
    start = time.monotonic()
    deadline = start + args.timeout
    try:
        conn.connect()
        connected = time.monotonic()
        result["connect_ms"] = round((connected - start) * 1000, 3)
        if connected >= deadline:
            raise TimeoutError
        timer = threading.Timer(deadline - connected, interrupt, (conn.sock,))
        timer.start()
        phase = "request"
        headers = {"Host": args.host} if args.host else {}
        conn.request("GET", args.path, headers=headers)
        phase = "headers"
        response = conn.getresponse()
        result["headers_ms"] = round((time.monotonic() - start) * 1000, 3)
        result["status"] = response.status
        if response.status != 200:
            result["outcome"] = (
                "problem_json"
                if response.headers.get_content_type() == "application/problem+json"
                else "http_error"
            )
        else:
            phase = "body"
            limit = 256 * 1024
            body = response.read(limit + 1)
            if len(body) > limit:
                result["outcome"] = "too_large"
            elif response.length:
                result["outcome"] = "incomplete"
            else:
                payload = json.loads(body)
                matches = isinstance(payload, dict) and all(
                    key in payload and type(payload[key]) is type(value) and payload[key] == value
                    for key, value in args.expect.items()
                )
                result["outcome"] = "ready" if matches else "unexpected_json"
    except (TimeoutError, socket.timeout):
        result["outcome"] = "timeout"
    except (ValueError, RecursionError):
        result["outcome"] = "invalid_json"
    except (HTTPException, OSError):
        pass
    finally:
        end = time.monotonic()
        if timer is not None:
            timer.cancel()
            timer.join()
        if response is not None:
            response.close()
        conn.close()
    if end >= deadline:
        result["outcome"] = "timeout"
    if result["outcome"] in ("transport_error", "timeout"):
        result["phase"] = phase
    result["elapsed_ms"] = round((end - start) * 1000)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", required=True, type=int, help="Published TCP port on 127.0.0.1")
    parser.add_argument("--path", required=True, help="Read-only HTTP path beginning with /")
    parser.add_argument("--host", help="Optional Host header for local ingress")
    parser.add_argument("--expect", required=True, type=json.loads,
                        help="JSON object with required top-level scalar fields")
    parser.add_argument("--timeout", type=float, default=5, help="Deadline in seconds for each request")
    parser.add_argument("--attempts", type=int, default=1, help="Maximum requests, including the first")
    parser.add_argument("--interval", type=float, default=2, help="Seconds between attempts")
    parser.add_argument("--allow-recovery", action="store_true",
                        help="Accept a later success. By default a failed first response fails the check.")
    args = parser.parse_args()
    if not 1 <= args.port <= 65535:
        parser.error("port must be between 1 and 65535")
    if not re.fullmatch(r"/(?!/)[!-~]*", args.path) or "#" in args.path:
        parser.error("use a local path without a fragment")
    if args.host is not None and not re.fullmatch(r"[a-zA-Z0-9.-]+(:[0-9]{1,5})?", args.host):
        parser.error("use a hostname with an optional port")
    if not isinstance(args.expect, dict) or not args.expect or any(
        isinstance(value, (list, dict)) for value in args.expect.values()
    ):
        parser.error("expect must contain one or more top-level scalar fields")
    if not (1 <= args.attempts <= 60 and 0 < args.timeout <= 60 and 0 <= args.interval <= 60):
        parser.error("use 1 to 60 attempts, a positive timeout and delays up to 60 seconds")

    attempts = []
    for i in range(args.attempts):
        if i:
            time.sleep(args.interval)
        attempts.append(probe(args))
        if attempts[-1]["outcome"] == "ready":
            break
    first = attempts[0]["outcome"] == "ready"
    ready = attempts[-1]["outcome"] == "ready"
    print(json.dumps({"first_ready": first, "ready": ready, "attempts": attempts}))
    return 0 if first or (args.allow_recovery and ready) else 1


if __name__ == "__main__":
    raise SystemExit(main())
