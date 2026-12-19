"""Exercise the actual CLI in a PTY against a loopback model catalog and release feed."""

import concurrent.futures
import http.server
import json
import os
from pathlib import Path
import shutil
import ssl
import subprocess
import tempfile
import threading
import time
import unittest

BINARY = Path(os.environ.get("FISH_QA_BIN", "target/debug/fishaudio")).resolve()


class Fixture(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_CONNECT(self):
        # Only the synthetic model catalog is served. Nothing is forwarded.
        if self.path != "api.fish.audio:443":
            self.send_error(403)
            return
        self.send_response(200)
        self.end_headers()
        with self.server.tls.wrap_socket(self.connection, server_side=True) as tls:
            Fixture(tls, self.client_address, self.server)

    def do_GET(self):
        if self.path == "/compat/v1/models":
            body = b'{"data":[]}'
            status = 200
        else:
            self.server.requests.append((self.path, self.headers.get("Authorization")))
            self.server.gate.wait(6)
            body = b'{"version":"9.9.9"}'
            status = self.server.status
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


@unittest.skipUnless(
    os.name == "posix" and shutil.which("openssl") and BINARY.is_file(),
    "requires a POSIX PTY, OpenSSL and a built CLI",
)
class NoticeTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.temp.cleanup)
        root = Path(cls.temp.name)
        cls.cert = root / "cert.pem"
        (root / "openssl.cnf").write_text(
            "[req]\nprompt=no\ndistinguished_name=dn\nx509_extensions=ext\n"
            "[dn]\nCN=api.fish.audio\n[ext]\nsubjectAltName=DNS:api.fish.audio\n"
            "basicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n"
        )
        subprocess.run(
            [
                "openssl",
                "req",
                "-new",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-days",
                "1",
                "-config",
                "openssl.cnf",
                "-keyout",
                "key.pem",
                "-out",
                "cert.pem",
            ],
            cwd=root,
            check=True,
            capture_output=True,
        )
        cls.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Fixture)
        cls.server.tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        cls.server.tls.load_cert_chain(cls.cert, root / "key.pem")
        cls.server.gate = threading.Event()
        cls.server.requests = []
        threading.Thread(target=cls.server.serve_forever, daemon=True).start()
        cls.addClassCleanup(cls.server.server_close)
        cls.addClassCleanup(cls.server.shutdown)

    def setUp(self):
        self.server.requests.clear()
        self.server.gate.set()
        self.addCleanup(self.server.gate.set)
        self.server.status = 200
        self.home = Path(tempfile.mkdtemp(dir=self.temp.name))
        self.config = self.home / "config"
        local = f"http://127.0.0.1:{self.server.server_port}"
        self.env = dict(
            HOME=str(self.home),
            PATH=os.defpath,
            FISHAUDIO_CONFIG_DIR=str(self.config),
            FISHAUDIO_RELEASE_BASE_URL=local,
            FISHAUDIO_UPDATE_CHECK="1",
            HTTPS_PROXY=local,
            NO_PROXY="127.0.0.1",
            SSL_CERT_FILE=str(self.cert),
        )

    def cli(self, *args, env=None, redirect=False, code=0):
        master, slave = os.openpty()
        data = bytearray()

        def drain():
            try:
                while chunk := os.read(master, 8192):
                    data.extend(chunk)
            except OSError:
                pass  # Linux returns EIO when the last slave closes.

        reader = threading.Thread(target=drain, daemon=True)
        reader.start()
        try:
            proc = subprocess.run(
                [BINARY, *(args or ("tts", "models"))],
                env={**self.env, **(env or {})},
                cwd=self.home,
                stdin=slave,
                stdout=subprocess.DEVNULL if redirect else slave,
                stderr=slave,
                timeout=10,
            )
        finally:
            os.close(slave)
            reader.join(2)
            os.close(master)
        self.assertFalse(reader.is_alive(), "worker kept the terminal open")
        output = data.decode()
        self.assertEqual(proc.returncode, code, output)
        return output.count("Run `fa update`")

    def wait_for(self, predicate):
        deadline = time.monotonic() + 8
        while not predicate():
            self.assertLess(time.monotonic(), deadline, self.server.requests)
            time.sleep(0.02)

    def test_detached_and_deduplicated(self):
        self.server.gate.clear()
        self.assertEqual(self.cli(), 0)
        self.wait_for(lambda: self.server.requests)
        # The foreground has already exited while the release server is still blocked.
        files = list((self.config / "updates").glob("*.json"))
        self.assertEqual(len(files), 1)

        def latest():
            return json.loads(files[0].read_text())["latest"]

        self.assertIsNone(latest())
        self.server.gate.set()
        self.wait_for(latest)
        with concurrent.futures.ThreadPoolExecutor(5) as pool:
            self.assertEqual(sum(pool.map(lambda _: self.cli(), range(20))), 1)
        self.assertEqual(self.cli(), 0)
        self.assertEqual(self.server.requests, [("/latest.json", None)])

    def test_failures_back_off_across_processes(self):
        self.server.status = 503
        with concurrent.futures.ThreadPoolExecutor(5) as pool:
            self.assertEqual(sum(pool.map(lambda _: self.cli(), range(20))), 0)
        self.wait_for(lambda: self.server.requests)
        self.assertEqual(self.cli(), 0)
        self.assertEqual(len(self.server.requests), 1)

    def test_no_passive_traffic(self):
        self.cli("api", "show", "GET", "/model")
        self.cli("tts", "models", "missing", code=2)
        self.cli("tts", "models", "--json")
        self.cli(env={"CI": "1"})
        self.cli(env={"FISHAUDIO_UPDATE_CHECK": "0"})
        self.cli(redirect=True)
        self.cli("update", "--check", "--version", "99.0.0", "--json")
        self.assertFalse(self.config.exists())
        self.assertEqual(self.server.requests, [])
