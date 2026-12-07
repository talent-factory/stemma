#!/usr/bin/env python3
"""A TCP proxy on loopback that times the HTTP/1.1 requests between a client and a hub.

Usage: http-timing-proxy.py LISTEN_PORT HUB_PORT LOG_FILE

Used by scripts/measure-transfer.sh (STEMMA-323). It parses only the request line and the status
line: a chunk from the client that begins with a method after the hub has sent any bytes starts a
new request. For each request it appends one line of tab-separated fields to LOG_FILE:

    start  method  path  bytes_up  bytes_down  upload_s  wait_s  download_s  status

`start` is the time of the first byte of the request (seconds since the epoch), `bytes_up` and
`bytes_down` the bytes on the wire in each direction (headers included, after the content
encoding), `upload_s` the time from the first to the last byte of the request, `wait_s` the time
from the last byte of the request to the first byte of the final answer (an interim `1xx` answer
does not count there, but its bytes count in `bytes_down`), which holds the work of the hub
before it writes, and `download_s` the time from that byte to the last byte of the answer. An
answer that the hub streams while it computes (a fetch) counts its work in `download_s`. `status`
is the status code of the answer; a request without an answer has `-` in `wait_s`, `download_s`
and `status`.

The line of a request is written when the next request of its connection begins or when the
connection closes. LOG_FILE.open always holds the number of connections that are open, so that a
caller can wait for 0 before it reads LOG_FILE. Errors of a connection go to the standard error.
"""

import os
import socket
import sys
import threading
import time

METHODS = (b"GET ", b"POST ", b"PUT ", b"DELETE ", b"HEAD ")


class Log:
    """The file of the lines, and the count of open connections beside it."""

    def __init__(self, path):
        self.path = path
        self.file = open(path, "a", encoding="utf-8")
        self.lock = threading.Lock()
        self.open = 0
        self._write_open()

    def _write_open(self):
        # Written beside and renamed, so that a reader never sees an empty file.
        with open(self.path + ".open.new", "w", encoding="utf-8") as f:
            f.write(f"{self.open}\n")
        os.replace(self.path + ".open.new", self.path + ".open")

    def opened(self, change):
        with self.lock:
            self.open += change
            self._write_open()

    def write(self, line):
        with self.lock:
            self.file.write(line + "\n")
            self.file.flush()


class Exchange:
    """The state of one connection: the request in progress, and the log that its lines go to."""

    def __init__(self, log):
        self.log = log
        self.request = None
        self.guard = threading.Lock()

    def flush(self):
        r = self.request
        if r is None:
            return
        self.request = None
        if r["first_down"] is None:
            wait, download, status = "-", "-", "-"
        else:
            last_down = r["last_down"] or r["first_down"]
            wait = f"{r['first_down'] - r['last_up']:.6f}"
            download = f"{last_down - r['first_down']:.6f}"
            status = r["status"]
        self.log.write(
            "\t".join(
                [
                    f"{r['start']:.6f}",
                    r["method"],
                    r["path"],
                    str(r["up"]),
                    str(r["down"]),
                    f"{r['last_up'] - r['start']:.6f}",
                    wait,
                    download,
                    status,
                ]
            )
        )

    def from_client(self, data, now):
        with self.guard:
            r = self.request
            if r is None or (r["down"] > 0 and data.startswith(METHODS)):
                self.flush()
                head = data.split(b"\r\n", 1)[0].split(b" ")
                method = head[0].decode("ascii", "replace") if head else "?"
                path = head[1].decode("ascii", "replace") if len(head) > 1 else "?"
                self.request = {
                    "start": now,
                    "method": method,
                    "path": path,
                    "up": 0,
                    "down": 0,
                    "last_up": now,
                    "first_down": None,
                    "last_down": None,
                    "status": "?",
                }
                r = self.request
            r["up"] += len(data)
            r["last_up"] = now

    def from_hub(self, data, now):
        with self.guard:
            r = self.request
            if r is None:
                return
            r["down"] += len(data)
            if r["first_down"] is None:
                # Interim answers such as `100 Continue` do not count; the final one may follow
                # in the same chunk.
                while data.startswith(b"HTTP/1.") and data[9:10] == b"1":
                    end = data.find(b"\r\n\r\n")
                    data = data[end + 4 :] if end >= 0 else b""
                if not data:
                    return
                if data.startswith(b"HTTP/1."):
                    r["status"] = data[9:12].decode("ascii", "replace")
            if r["first_down"] is None:
                r["first_down"] = now
            r["last_down"] = now


def pipe(source, sink, record, done, name):
    try:
        while True:
            data = source.recv(1 << 16)
            if not data:
                break
            record(data, time.time())
            sink.sendall(data)
    except OSError as error:
        print(f"{name}: {error}", file=sys.stderr, flush=True)
    finally:
        for s in (sink, source):
            try:
                s.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
        done.set()


def serve(client, hub_port, log):
    """Carries one connection; the caller counted it as open, and this counts it as closed."""
    try:
        try:
            hub = socket.create_connection(("127.0.0.1", hub_port))
        except OSError as error:
            print(f"connect to the hub: {error}", file=sys.stderr, flush=True)
            return
        exchange = Exchange(log)
        up_done, down_done = threading.Event(), threading.Event()
        threading.Thread(
            target=pipe,
            args=(client, hub, exchange.from_client, up_done, "client to hub"),
            daemon=True,
        ).start()
        threading.Thread(
            target=pipe,
            args=(hub, client, exchange.from_hub, down_done, "hub to client"),
            daemon=True,
        ).start()
        up_done.wait()
        down_done.wait()
        with exchange.guard:
            exchange.flush()
        hub.close()
    finally:
        client.close()
        log.opened(-1)


def main():
    if len(sys.argv) != 4:
        print(__doc__, file=sys.stderr)
        sys.exit(2)
    listen_port, hub_port, path = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3]
    log = Log(path)
    server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    server.bind(("127.0.0.1", listen_port))
    server.listen(64)
    print(f"proxy listening on 127.0.0.1:{listen_port}", flush=True)
    while True:
        client, _ = server.accept()
        log.opened(+1)
        threading.Thread(target=serve, args=(client, hub_port, log), daemon=True).start()


if __name__ == "__main__":
    main()
