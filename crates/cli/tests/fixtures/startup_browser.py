"""Exercise real host startup. All host processes, keys, sockets and data are fixture-owned."""
import base64
import contextlib
import fcntl
import hashlib
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
import re
from pathlib import Path
import secrets
import select
import signal
import socket
import sqlite3
import struct
import subprocess
import sys
import tempfile
import termios
import threading
import time

CLI = Path(sys.argv[1]).resolve()
# A signed public card. The private fixture key was discarded.
CARD = {"id":"Xsk-jRPwId1Oy5FE2dr4CKhkPcADfE9p9bN_C-0hDLY","key":"kMs7jd4dpAfw4kQf4uTybwrVSm6uaKBJVDhb9l72j5Y","card":{"p":"eyJ2IjoxLCJ0eXAiOiJtYWNoaW5lX2NhcmQiLCJob3N0IjoiWHNrLWpSUHdJZDFPeTVGRTJkcjRDS2hrUGNBRGZFOXA5Yk5fQy0waERMWSIsImFnZW50X2tleSI6ImtNczdqZDRkcEFmdzRrUWY0dVR5YndyVlNtNnVhS0JKVkRoYjlsNzJqNVkiLCJsYWJlbCI6IlRlc3QgbWFjaGluZSJ9","s":"6VQvqmPDGUf1qBWRLrnVHKm1IMrY2jR1ppZyRCGgU2FhDmlz8cnS55UBk8DM6WocrgbkWLxaw7Zylk7vPopuCQ"}}
GRANTS = sorted("history.read session.write session.start session.reopen session.pr_comment session.manage_sharing host.settings_read host.settings_write passkey.manage browser_trust.manage".split())


def browser(label):
    # Generate a real P-256 public point. Only public bytes leave this function.
    private = subprocess.check_output(["openssl", "ecparam", "-genkey", "-name", "prime256v1", "-noout"])
    der = subprocess.check_output(["openssl", "pkey", "-pubout", "-outform", "DER"], input=private)
    raw = der[-65:]
    assert raw[0] == 4
    kid = base64.urlsafe_b64encode(hashlib.sha256(raw).digest()).decode().rstrip("=")
    return dict(kid=kid, public_key=base64.b64encode(raw).decode(), label=label,
                alg="es256", created_at="2026-11-29T12:00:00Z")


class Directory(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        if self.headers.get("Cookie") != self.server.cookie:
            self.send_error(401)
            return
        if self.path == "/api/host-relay":
            result = {"hosts": [CARD]}
        elif self.path.partition("?")[0] == "/api/me":
            if self.server.mode == "stall":
                time.sleep(4)
            result = {"email": "fixture@example.test"}
        elif self.path.startswith("/api/user-keys?"):
            self.server.listing.set()
            if self.server.mode == "stall":
                time.sleep(9)
                return
            keys = self.server.keys
            if self.server.mode == "headless":
                keys = [None, {"kid": 7}, dict(keys[0], alg="unsupported"), *keys, *self.server.extra_keys]
            result = {"users": [{"email": "fixture@example.test", "keys": keys}]}
            if self.server.mode == "headless":
                result["users"].insert(0, {"email": "fixture@example.test.invalid", "keys": [None]})
            if self.server.mode == "oversize":
                result["padding"] = "x" * (256 * 1024)
        else:
            self.send_error(404)
            return
        data = json.dumps(result).encode()
        if self.server.mode == "upgrade" and self.path.startswith("/api/user-keys?"):
            data = data.ljust(549)  # One user, two synthetic public keys, measured response size.
        self.send_response(200)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        with contextlib.suppress(BrokenPipeError, ConnectionResetError):
            self.wfile.write(data)


class Output:
    def __init__(self, fd):
        self.fd = fd
        self.pending = b""

    def until(self, marker, seconds=8):
        start = time.monotonic()
        while marker not in self.pending:
            left = seconds - (time.monotonic() - start)
            if left <= 0 or not select.select([self.fd], [], [], left)[0]:
                raise AssertionError(f"missing {marker!r}, output {self.pending[-1000:]!r}")
            chunk = os.read(self.fd, 4096)
            assert chunk, self.pending[-1000:]
            self.pending += chunk
        pos = self.pending.index(marker) + len(marker)
        result, self.pending = self.pending[:pos], self.pending[pos:]
        return result


def socket_request(runtime, kind):
    with socket.socket(socket.AF_UNIX) as sock:
        sock.settimeout(2)
        sock.connect(str(runtime / "host.sock"))
        msg = json.dumps({"type": kind}).encode()
        sock.sendall(struct.pack(">I", len(msg)) + msg)
        with sock.makefile("rb") as reader:
            size, = struct.unpack(">I", reader.read(4))
            return json.loads(reader.read(size))


def run(mode):
    with tempfile.TemporaryDirectory(dir="/tmp") as temp, ThreadingHTTPServer(("127.0.0.1", 0), Directory) as stub:
        home = Path(temp)
        runtime = home / "host"
        runtime.mkdir(mode=0o700)
        env = dict(PATH=os.environ["PATH"], HOME=temp, XDG_CONFIG_HOME=str(home/"config"), TERM="xterm",
                   CONVERSATIONS_HOST_DIR=str(runtime))
        if mode == "optout":
            env["CONVERSATIONS_NO_STARTUP_BROWSER_APPROVAL"] = "1"
        stub.mode = mode
        stub.keys = [browser(x) for x in ["Blocked", "Phone\u202e", "Recovery", "Unanswered"]]
        if mode == "upgrade":
            stub.keys = stub.keys[:2]
            subprocess.run([CLI, "credential", "identity"], cwd=home, env=env,
                           stdout=subprocess.DEVNULL, check=True)
            with sqlite3.connect(runtime / "authz.db") as db:
                db.executescript("""
                    ALTER TABLE credentials DROP COLUMN approver;
                    ALTER TABLE grants DROP COLUMN approver;
                    ALTER TABLE session_interactions DROP COLUMN drain_pending;
                    DROP TABLE independent_pairings;
                    DROP TABLE grant_approvals;
                    DROP TABLE channel_generations;
                    DROP TABLE pairing_activations;
                    DROP TABLE legacy_credentials;
                    DROP TABLE legacy_grant_epochs;
                    DROP TABLE agent_message_audit;
                    DROP TABLE paired_session_routes;
                    DROP TABLE refused_browser_keys;
                    PRAGMA user_version=18;
                """)
        stub.extra_keys = [browser(f"Extra {i}") for i in range(18)] if mode == "headless" else []
        stub.cookie = "conversations.sid=" + secrets.token_hex(16)
        stub.listing = threading.Event()
        server = f"http://127.0.0.1:{stub.server_port}"
        config = (home/"Library/Application Support" if sys.platform == "darwin" else home/"config") / "arrakis-conversations"
        config.mkdir(parents=True)
        credentials = config / "credentials.json"
        credentials.write_text(json.dumps({"servers": {server: stub.cookie}}))
        credentials.chmod(0o600)
        threading.Thread(target=stub.serve_forever, daemon=True).start()
        with socket.socket() as reservation:
            reservation.bind(("127.0.0.1", 0))
            port = reservation.getsockname()[1]
        (runtime/"config.json").write_text(json.dumps({"web":{"enabled":True,"port":port}}))
        command = [CLI, "--server", server, "host", "--backend", "normal"]
        interactive = mode in ("terminal", "machine")
        if interactive:
            master, slave = os.openpty()
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 32, 0, 0))
            saved = termios.tcgetattr(slave)
            # The fixture owns the controlling PTY and keeps it alive after the
            # host exits, as an SSH shell does. Darwin revokes a session leader's
            # terminal at exit, which would prevent checking its saved termios.
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
            proc = subprocess.Popen(command, cwd=home, env=env, stdin=slave, stdout=slave, stderr=slave)
            output = Output(master)
        else:
            proc = subprocess.Popen(command, cwd=home, env=env, stdin=subprocess.DEVNULL,
                                    stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            output = Output(proc.stdout.fileno())
        try:
            if interactive:
                first = output.until(b"Skip for now")
                menu = re.sub(rb"\x1b\[[0-9;?]*[A-Za-z]", b"", first)
                print(menu[menu.index(b"No browser is approved"):].decode().strip())
                os.write(master, b"\r")
                text = output.until(b"[p] pair here")
                assert b"Test machine" in text
                output.until(b"> ")
                print(text[text.index(b"Account directory"):].decode().strip())
                if mode == "terminal":
                    os.write(master, b"n\n")
                    question = output.until(b"> ")
                    assert stub.keys[0]["kid"].encode() in question
                    bootstrap = socket_request(runtime, "web_bootstrap")["url"]
                    assert bootstrap.startswith(f"http://localhost:{port}/#token=")
                    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=2)
                    headers = {"Origin":f"http://127.0.0.1:{port}", "Content-Type":"application/json"}
                    def request(path, payload=None, expected=200):
                        conn.request("POST" if payload else "GET", path, json.dumps(payload) if payload else None, headers)
                        response = conn.getresponse()
                        body = response.read()
                        assert response.status == expected, (path, response.status)
                        if cookie := response.getheader("Set-Cookie"):
                            headers["Cookie"] = cookie.split(";")[0]
                        return json.loads(body) if body else None
                    request("/api/unlock", {"token":bootstrap.split("#token=")[1]})
                    request("/api/status")
                    with sqlite3.connect(runtime/"authz.db") as db:
                        db.execute("CREATE TRIGGER fail_one BEFORE INSERT ON credentials WHEN NEW.label='Blocked' BEGIN SELECT RAISE(FAIL,'fixture'); END")
                        os.write(master, b"a\n")
                        question = output.until(b"> ")
                        assert b"Approval failed" in question
                        assert b'Phone\\u{202E}' in question and stub.keys[1]["kid"].encode() in question
                        print(question.decode().strip())
                        os.write(master, b"a\n")
                        result = output.until(b"> ")
                        assert b"Approved" in result and stub.keys[2]["kid"].encode() in result
                        print(result.split(b"Account directory")[0].decode().strip())
                        kid, key = db.execute("SELECT cred_id, public_key FROM credentials WHERE alg='es256'").fetchone()
                        assert kid == stub.keys[1]["kid"] and key == base64.b64decode(stub.keys[1]["public_key"])
                        assert [cap for cap, in db.execute("SELECT cap FROM grants WHERE cred_id=? ORDER BY cap",(kid,))] == GRANTS
                        os.write(master, b"r\n")
                        output.until(b"> ")
                        os.write(master, b"y\n")
                        refusal = output.until(b"> ")
                        assert b"Refused permanently." in refusal
                        print(refusal.split(b"Account directory")[0].decode().strip())
                        waiting = request("/api/waiting-keys")["keys"]
                        recovery, = [k for k in waiting if k["previously_refused"]]
                        assert recovery["kid"] == stub.keys[2]["kid"]
                        approval = {**{k: recovery[k] for k in ("kid", "label", "public_key")},
                                    "compared": True, "grants": GRANTS}
                        db.execute("CREATE TRIGGER fail_cleanup BEFORE DELETE ON refused_browser_keys BEGIN SELECT RAISE(FAIL,'fixture'); END")
                        request("/api/trust", approval, expected=400)
                        assert db.execute("SELECT count(*) FROM credentials WHERE cred_id=?", (recovery["kid"],)).fetchone() == (0,)
                        assert db.execute("SELECT count(*) FROM refused_browser_keys").fetchone() == (1,)
                        db.execute("DROP TRIGGER fail_cleanup")
                        request("/api/trust", approval)
                        assert db.execute("SELECT count(*) FROM refused_browser_keys").fetchone() == (0,)
                        assert db.execute("SELECT count(*) FROM credentials WHERE alg='es256'").fetchone() == (2,)
                        stored = db.execute("SELECT kind, public_key FROM credentials WHERE cred_id=?", (recovery["kid"],)).fetchone()
                        assert stored == ("owner", base64.b64decode(recovery["public_key"]))
                        assert [row[0] for row in db.execute("SELECT cap FROM grants WHERE cred_id=? ORDER BY cap", (recovery["kid"],))] == GRANTS
                    conn.close()
            elif mode == "upgrade":
                text = output.until(b"Run conversations open on this host and choose Waiting for approval.")
                assert b"2 browser key(s) waiting" in text
            elif mode == "optout":
                output.until(b"pair with: conversations machine pair")
                assert not stub.listing.wait(1)
            elif mode == "headless":
                text = output.until(b"Run conversations open on this host and choose Waiting for approval.").decode()
                assert "Skipped 3 invalid browser directory entries." in text
                assert "2 more browser keys are waiting." in text
                hint = text[text.index("No terminal: skipping the browser"):]
                assert "20 browser key(s) waiting" in hint
                assert stub.extra_keys[15]["kid"] in hint and stub.extra_keys[16]["kid"] not in hint
                print(hint)
            else:
                assert stub.listing.wait(8)
                assert socket_request(runtime, "web_bootstrap")["type"] == "web_bootstrap"
                text = output.until(b"Run conversations open to approve later.", 8 if mode == "stall" else 3).decode()
                assert ("timed out after 10 seconds" if mode == "stall" else "directory response too large") in text
                print(text[text.index("Cannot list browser keys"):])
            assert socket_request(runtime, "web_bootstrap")["type"] == "web_bootstrap"
            if interactive:
                changed = termios.tcgetattr(slave)
                changed[3] ^= termios.ECHO
                termios.tcsetattr(slave, termios.TCSANOW, changed)
                # A real terminal emulator keeps consuming output through exit.
                stop = threading.Event()
                def drain():
                    while not stop.is_set():
                        if select.select([master], [], [], 0.1)[0]:
                            os.read(master, 4096)
                drainer = threading.Thread(target=drain, daemon=True)
                drainer.start()
            proc.send_signal(signal.SIGINT)
            assert proc.wait(timeout=3) == 0
            if interactive:
                stop.set()
                drainer.join()
                assert termios.tcgetattr(slave) == saved
            if mode != "terminal":
                with sqlite3.connect(runtime/"authz.db") as db:
                    assert db.execute("SELECT count(*) FROM credentials WHERE alg='es256'").fetchone() == (0,)
            print(f"{mode}: host served, SIGINT exited cleanly", flush=True)
        finally:
            if proc.poll() is None:
                proc.kill()
            if interactive:
                os.close(master)
                os.close(slave)
            proc.wait(timeout=3)
            stub.shutdown()


if sys.argv[2:3] == ["--session"]:
    signal.signal(signal.SIGHUP, signal.SIG_IGN)
    run(sys.argv[3])
else:
    for scenario in sys.argv[2:] or ["upgrade", "terminal", "machine", "headless", "optout", "oversize", "stall"]:
        subprocess.run([sys.executable, "-u", __file__, CLI, "--session", scenario],
                       start_new_session=True, check=True, timeout=35)
