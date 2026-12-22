"""Plain Git over HTTP: `git http-backend` behind the smallest useful server.

This is the yardstick. One thread per connection, no authentication, no
limits, default Git settings. Local benchmarking only.
"""

import argparse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import ssl
import subprocess
import sys
from threading import Thread
from urllib.parse import urlsplit

from common import WINDOWS, client_env

CHUNK = 256 * 1024
ROUTES = {"/octo/docs.git": "/gh-docs", "/octo/other.git": "/gh-other"}


def exactly(source, size):
    while size:
        part = source.read(min(size, CHUNK))
        if not part:
            raise ConnectionError("truncated request")
        size -= len(part)
        yield part


def body(handler):
    if "chunked" not in handler.headers.get("transfer-encoding", "").lower():
        yield from exactly(handler.rfile, int(handler.headers.get("content-length", 0)))
        return
    while size := int(handler.rfile.readline().split(b";")[0], 16):
        yield from exactly(handler.rfile, size)
        handler.rfile.readline()
    handler.rfile.readline()


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def serve(self):
        self.close_connection = True
        url = urlsplit(self.path)
        route = next((r for r in ROUTES if url.path.startswith(f"{r}/")), None)
        if route is None:
            self.send_error(404)
            return
        env = client_env(
            GIT_PROJECT_ROOT=str(self.server.root), GIT_HTTP_EXPORT_ALL="1", REMOTE_USER="bench",
            PATH_INFO=ROUTES[route] + url.path[len(route):], QUERY_STRING=url.query,
            REQUEST_METHOD=self.command, CONTENT_TYPE=self.headers.get("content-type", ""),
            GIT_PROTOCOL=self.headers.get("git-protocol", ""), REMOTE_ADDR="127.0.0.1",
            HTTP_CONTENT_ENCODING=self.headers.get("content-encoding", ""),
            settings=self.server.settings,
        )
        child = subprocess.Popen([self.server.backend], env=env, stdin=subprocess.PIPE,
                                 stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, bufsize=0)

        def feed():
            try:
                for part in body(self):
                    view = memoryview(part)
                    while view:
                        view = view[child.stdin.write(view):]
            except OSError:
                pass
            finally:
                child.stdin.close()

        feeder = Thread(target=feed, daemon=True)
        feeder.start()
        try:
            head = b""
            while b"\r\n\r\n" not in head:
                part = child.stdout.read(8192)
                if not part:
                    self.send_error(502)
                    return
                head += part
            head, rest = head.split(b"\r\n\r\n", 1)
            status, lines = b"200 OK", []
            for line in head.split(b"\r\n"):
                if line.lower().startswith(b"status:"):
                    status = line.split(b":", 1)[1].strip()
                else:
                    lines.append(line)
            self.connection.sendall(
                b"\r\n".join([b"HTTP/1.1 " + status, *lines, b"Connection: close"]) + b"\r\n\r\n" + rest)
            buffer = bytearray(CHUNK)
            view = memoryview(buffer)
            while size := child.stdout.readinto(buffer):
                self.connection.sendall(view[:size])
        except OSError:
            child.kill()
        finally:
            child.stdout.close()
            child.wait()
            feeder.join()

    do_GET = do_POST = serve

    def finish(self):
        super().finish()
        if isinstance(self.connection, ssl.SSLSocket):
            # The response ends with the connection, so end it the way TLS clients expect.
            try:
                self.connection.settimeout(5)
                self.connection.unwrap()
            except OSError:
                pass


class Server(ThreadingHTTPServer):
    request_queue_size = 512
    daemon_threads = True

    def handle_error(self, *_):
        pass


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--check-objects", action="store_true", help="verify every pushed object")
    parser.add_argument("--tls", nargs=2, metavar=("CERT", "KEY"), help="serve HTTPS")
    args = parser.parse_args()
    server = Server(("127.0.0.1", 0), Handler)
    server.root = args.root
    server.settings = {"receive.fsckObjects": "true"} if args.check_objects else {}
    core = Path(subprocess.check_output(["git", "--exec-path"], text=True).strip())
    server.backend = str(core / ("git-http-backend.exe" if WINDOWS else "git-http-backend"))
    if args.tls:
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(*args.tls)
        # Leave the handshake to each connection's own thread.
        server.socket = context.wrap_socket(server.socket, server_side=True, do_handshake_on_connect=False)
    print(json.dumps({"git": f"{'https' if args.tls else 'http'}://127.0.0.1:{server.server_port}"}), flush=True)
    Thread(target=server.serve_forever, daemon=True).start()
    sys.stdin.read()


if __name__ == "__main__":
    main()
