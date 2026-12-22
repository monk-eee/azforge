"""Disposable TLS terminator for an internal, synthetic proof network only."""

import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import ipaddress
import os
from pathlib import Path
import socket
import ssl
import subprocess
import sys

HOSTS = ("api.github.com", "github.com", "dev.azure.com", "acme.visualstudio.com")
LIMIT = 8 * 1024 * 1024


def openssl(*args):
    subprocess.run(["openssl", *args], check=True, timeout=30, capture_output=True)


class Forward(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        if self.headers.get("Host") not in HOSTS or not self.path.startswith("/"):
            return self.send_error(400)
        size = int(self.headers.get("Content-Length", 0))
        if not 0 <= size <= LIMIT or self.headers.get("Transfer-Encoding"):
            return self.send_error(413)
        headers = {k: v for k, v in self.headers.items()
                   if k.lower() in ("authorization", "accept", "content-type", "user-agent", "host")}
        conn = http.client.HTTPConnection(self.server.backends[self.headers["Host"]], 10070, timeout=30)
        try:
            conn.request(self.command, self.path, self.rfile.read(size), headers)
            response = conn.getresponse()
            body = response.read(LIMIT + 1)
            if len(body) > LIMIT:
                return self.send_error(502)
            self.send_response(response.status)
            for name in ("Content-Type", "WWW-Authenticate", "Cache-Control"):
                if response.getheader(name):
                    self.send_header(name, response.getheader(name))
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
        finally:
            conn.close()

    do_POST = do_GET
    do_OPTIONS = do_GET
    do_HEAD = do_GET


def certificate(hosts):
    os.umask(0o077)
    openssl("req", "-new", "-x509", "-newkey", "rsa:2048", "-noenc", "-days", "1",
            "-subj", "/CN=Azforge disposable test CA", "-keyout", "ca.key", "-out", "ca.pem",
            "-addext", "basicConstraints=critical,CA:TRUE")
    openssl("req", "-new", "-newkey", "rsa:2048", "-noenc", "-subj", "/CN=Azforge",
            "-keyout", "server.key", "-out", "server.csr")
    Path("extensions").write_text("extendedKeyUsage=serverAuth\nsubjectAltName="
                                  + ",".join("DNS:" + host for host in hosts) + "\n")
    openssl("x509", "-req", "-days", "1", "-CA", "ca.pem", "-CAkey", "ca.key",
            "-CAcreateserial", "-in", "server.csr", "-extfile", "extensions", "-out", "server.pem")
    Path("ca.key").unlink()
    Path("ca.pem").chmod(0o644)


def main():
    if sys.argv[1:] == ["--issuer-certificate"]:
        os.chdir("/issuer")
        certificate(["identity"])
        for path in ("server.key", "server.pem"):
            os.chown(path, 65532, 65532)
        Path("/trust/ca.pem").write_bytes(Path("ca.pem").read_bytes())
        Path("/trust/ca.pem").chmod(0o644)
        return
    os.chdir("/proof")
    backends = {
        host: socket.gethostbyname("azforge-proof-azure" if host in ("dev.azure.com", "acme.visualstudio.com")
                                   else "azforge-proof-github")
        for host in HOSTS
    }
    if not all(ipaddress.ip_address(ip).is_private for ip in backends.values()):
        raise RuntimeError("expected a private Azforge backend")
    certificate(HOSTS)
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain("server.pem", "server.key")
    Path("server.key").unlink()
    with ThreadingHTTPServer(("0.0.0.0", 443), Forward) as server:
        server.backends = backends
        server.socket = context.wrap_socket(server.socket, server_side=True)
        print("TLS fixture ready", flush=True)
        server.serve_forever()


if __name__ == "__main__":
    main()
