"""Small HTTP load generator. Runs as its own process so Python's GIL is not the limit."""

import argparse
import json
import socket
import sys
from threading import Barrier, Thread
from time import perf_counter


class Connection:
    def __init__(self, address, request):
        self.address, self.request = address, request
        self.socket = None

    def fetch(self):
        """Send one request. Returns (status, body length)."""
        if self.socket is None:
            self.socket = socket.create_connection(self.address, timeout=60)
            self.socket.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        try:
            self.socket.sendall(self.request)
            data = bytearray()
            while (end := data.find(b"\r\n\r\n")) < 0:
                self._more(data)
            head = bytes(data[:end]).lower().split(b"\r\n")
            headers = dict(line.split(b":", 1) for line in head[1:])
            del data[:end + 4]
            if b"content-length" in headers:
                size = length = int(headers[b"content-length"])
                while len(data) < length:
                    self._more(data)
            else:
                size = 0
                while True:
                    while (end := data.find(b"\r\n")) < 0:
                        self._more(data)
                    part = int(data[:end].split(b";")[0], 16)
                    while len(data) < end + part + 4:
                        self._more(data)
                    del data[:end + part + 4]
                    size += part
                    if not part:
                        break
            if headers.get(b"connection", b"").strip() == b"close":
                self.close()
            return int(head[0].split()[1]), size
        except BaseException:
            self.close()
            raise

    def _more(self, data):
        part = self.socket.recv(262144)
        if not part:
            raise ConnectionError("server closed the connection")
        data += part

    def close(self):
        if self.socket:
            self.socket.close()
        self.socket = None


def worker(address, request, seconds, warmup, barrier, results):
    connection = Connection(address, request)
    barrier.wait()
    start = perf_counter()
    while (begin := perf_counter()) - start < seconds + warmup:
        try:
            status, size = connection.fetch()
        except OSError:
            status, size = 0, 0
        if begin - start >= warmup:
            now = perf_counter()
            results.append((status, now - begin, size, now - start - warmup))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("port", type=int)
    parser.add_argument("path")
    parser.add_argument("--connections", type=int, default=1)
    parser.add_argument("--seconds", type=float, default=5)
    parser.add_argument("--warmup", type=float, default=0.5)
    args = parser.parse_args()
    token = sys.stdin.readline().strip()
    request = (f"GET {args.path} HTTP/1.1\r\nHost: 127.0.0.1:{args.port}\r\n"
               f"Authorization: Bearer {token}\r\nUser-Agent: bench\r\n\r\n").encode()
    results, barrier = [], Barrier(args.connections)
    threads = [Thread(target=worker, args=(("127.0.0.1", args.port), request, args.seconds, args.warmup,
                                           barrier, results)) for _ in range(args.connections)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    json.dump(results, sys.stdout)


if __name__ == "__main__":
    main()
