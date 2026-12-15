"""Three processes share one SQLite counter on a local volume."""
import json
import sqlite3
import sys
import time
from contextlib import closing
from http.server import BaseHTTPRequestHandler
from socketserver import TCPServer

DATABASE = "/data/counter.db"


def initialize():
    with closing(sqlite3.connect(DATABASE)) as db, db:
        db.execute("CREATE TABLE IF NOT EXISTS counter (id INTEGER PRIMARY KEY, ticks INTEGER NOT NULL)")
        db.execute("INSERT OR IGNORE INTO counter VALUES (1, 0)")
    print("Database ready")


def work():
    print("Incrementing the counter once per second")
    with closing(sqlite3.connect(DATABASE)) as db:
        while True:
            with db:
                db.execute("UPDATE counter SET ticks = ticks + 1 WHERE id = 1")
            time.sleep(1)


class CounterHandler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path != "/":
            self.send_error(404)
            return
        with closing(sqlite3.connect(f"file:{DATABASE}?mode=ro", uri=True)) as db:
            ticks, = db.execute("SELECT ticks FROM counter WHERE id = 1").fetchone()
        body = (json.dumps({"ticks": ticks}) + "\n").encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)


def serve():
    # Avoid HTTPServer's reverse DNS lookup on an isolated network.
    with TCPServer(("0.0.0.0", 8080), CounterHandler) as server:
        print("Serving the counter on port 8080")
        server.serve_forever()


if __name__ == "__main__":
    roles = {"init": initialize, "worker": work, "web": serve}
    if len(sys.argv) != 2 or sys.argv[1] not in roles:
        sys.exit("usage: python3 counter.py init|worker|web")
    roles[sys.argv[1]]()
