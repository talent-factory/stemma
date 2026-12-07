#!/usr/bin/env python3
"""A TCP proxy on loopback that times the HTTP/1.1 requests between a client and a hub.

Usage: http-timing-proxy.py LISTEN_PORT HUB_PORT LOG_FILE

Used by scripts/measure-transfer.sh (STEMMA-323). It does not parse HTTP: a chunk from the
client that begins with a method after the hub has answered starts a new request. For each
request it appends one line of tab-separated fields to LOG_FILE:

    start  method  path  bytes_up  bytes_down  upload_s  wait_s  download_s

`start` is the time of the first byte of the request (seconds since the epoch), `bytes_up` and
`bytes_down` the bytes on the wire in each direction (headers included, after the content
encoding), `upload_s` the time from the first to the last byte of the request, `wait_s` the time
from the last byte of the request to the first byte of the answer, which holds the work of the
hub before it writes, and `download_s` the time from the first to the last byte of the answer.
An answer that the hub streams while it computes (a fetch) counts its work in `download_s`.
"""

import socket
import sys
import threading
import time

METHODS = (b"GET ", b"POST ", b"PUT ", b"DELETE ", b"HEAD ")


class Exchange:
    """The state of one connection: the request that runs and the lines written so far."""

    def __init__(self, log, lock):
        self.log = log
        self.lock = lock
        self.request = None
        self.guard = threading.Lock()

    def flush(self):
        r = self.request
        if r is None:
            return
        self.request = None
        first_down = r["first_down"] or r["last_up"]
        last_down = r["last_down"] or first_down
        line = "\t".join(
            [
                f"{r['start']:.6f}",
                r["method"],
                r["path"],
                str(r["up"]),
                str(r["down"]),
                f"{r['last_up'] - r['start']:.6f}",
                f"{first_down - r['last_up']:.6f}",
                f"{last_down - first_down:.6f}",
            ]
        )
        with self.lock:
            self.log.write(line + "\n")
            self.log.flush()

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
                }
                r = self.request
            r["up"] += len(data)
            r["last_up"] = now

    def from_hub(self, data, now):
        with self.guard:
            r = self.request
            if r is None:
                return
            if r["first_down"] is None:
                r["first_down"] = now
            r["down"] += len(data)
            r["last_down"] = now


def pipe(source, sink, record, done):
    try:
        while True:
            data = source.recv(1 << 16)
            if not data:
                break
            record(data, time.time())
            sink.sendall(data)
    except OSError:
        pass
    finally:
        for s in (sink, source):
            try:
                s.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
        done.set()


def serve(client, hub_port, log, lock):
    hub = socket.create_connection(("127.0.0.1", hub_port))
    exchange = Exchange(log, lock)
    up_done, down_done = threading.Event(), threading.Event()
    threading.Thread(
        target=pipe, args=(client, hub, exchange.from_client, up_done), daemon=True
    ).start()
    threading.Thread(
        target=pipe, args=(hub, client, exchange.from_hub, down_done), daemon=True
    ).start()
    up_done.wait()
    down_done.wait()
    with exchange.guard:
        exchange.flush()
    client.close()
    hub.close()


def main():
    listen_port, hub_port, path = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3]
    log = open(path, "a", encoding="utf-8")
    lock = threading.Lock()
    server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    server.bind(("127.0.0.1", listen_port))
    server.listen(64)
    print(f"proxy listening on 127.0.0.1:{listen_port}", flush=True)
    while True:
        client, _ = server.accept()
        threading.Thread(
            target=serve, args=(client, hub_port, log, lock), daemon=True
        ).start()


if __name__ == "__main__":
    main()
