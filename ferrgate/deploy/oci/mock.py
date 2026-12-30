#!/usr/bin/env python3
"""Stand-ins for Oracle's services, for a guest under QEMU's user network.

    mock.py DIR prepare   a throwaway web key and certificate, a throwaway root,
                          and the settings that name these stand-ins
    mock.py DIR serve     metadata (36081), identity (36082), vault (36083),
                          object store (36084, its bucket is DIR/bucket) and a
                          resolver over TCP (36053), on loopback

With ACME_ROOT, a PEM file, `prepare` names a certificate authority too: Pebble
on localhost:14000, whose root that is. The certificate made is then due.

Each checks what the real one checks: the machine's certificate, the request
signatures, the token. DIR/mode says how the vault behaves, read at each
request: `ok`, `deny` (403), `expire` (401 once, then ok) or `drop` (the
connection closed after each reply, without saying so). It never speaks to
Oracle and holds no real key.
"""

import base64
import datetime
import hashlib
import json
import os
import pathlib
import re
import socketserver
import ssl
import struct
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization as ser
from cryptography.hazmat.primitives.asymmetric import ec, padding, rsa, utils

DIR = pathlib.Path(sys.argv[1])
NAME = "demo.ferrix-os.org"
IDENTITY, VAULT, STORE = "auth.oci.test", "kms.oci.test", "objects.oci.test"
KEY, ACCOUNT = "ocid1.key.oc1.test.throwaway", "ocid1.key.oc1.test.account"
TENANCY = "ocid1.tenancy.oc1.." + "a" * 60
NOW = datetime.datetime.now(datetime.timezone.utc)


def b64(data):
    return base64.b64encode(data).decode()


def point(key):
    return b64(key.public_key().public_bytes(ser.Encoding.X962, ser.PublicFormat.UncompressedPoint))


def pem(key):
    return key.private_bytes(ser.Encoding.PEM, ser.PrivateFormat.PKCS8, ser.NoEncryption())


def certificate(name, key, names=(), ca=None, signer=None, days=(1, 7)):
    subject = x509.Name([x509.NameAttribute(x509.NameOID.SERIAL_NUMBER, name, _validate=False)])
    made = (
        x509.CertificateBuilder()
        .subject_name(subject)
        .issuer_name(ca.subject if ca else subject)
        .public_key(key.public_key())
        .serial_number(x509.random_serial_number())
        .not_valid_before(NOW - datetime.timedelta(days=days[0]))
        .not_valid_after(NOW + datetime.timedelta(days=days[1]))
        .add_extension(x509.BasicConstraints(ca=not ca, path_length=None), critical=True)
    )
    if names:
        made = made.add_extension(x509.SubjectAlternativeName([x509.DNSName(n) for n in names]), False)
    return made.sign(signer or key, hashes.SHA256())


def prepare():
    DIR.mkdir(parents=True, exist_ok=True)
    authority = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    root = certificate("test root", authority)
    services = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    server = certificate("test services", services, (IDENTITY, VAULT, STORE), root, authority)
    (DIR / "services.pem").write_bytes(server.public_bytes(ser.Encoding.PEM) + pem(services))
    web = ec.generate_private_key(ec.SECP384R1())
    due = os.environ.get("ACME_ROOT")
    leaf = certificate("test web", web, (NAME,), root, authority, (7, 2) if due else (1, 7))
    account = ec.generate_private_key(ec.SECP384R1())
    (DIR / "account.key").write_bytes(pem(account))
    (DIR / "bucket").mkdir(exist_ok=True)
    for old in (DIR / "bucket").iterdir():
        old.unlink()
    publisher = ec.generate_private_key(ec.SECP384R1())
    (DIR / "publisher.pem").write_bytes(pem(publisher))
    (DIR / "web.key").write_bytes(pem(web))
    (DIR / "root.pem").write_bytes(root.public_bytes(ser.Encoding.PEM))
    (DIR / "chain.pem").write_bytes(leaf.public_bytes(ser.Encoding.PEM))
    (DIR / "oracle.conf").write_text(
        f"metadata = 10.0.2.2:36081\nresolver = 10.0.2.2:36053\n"
        f"identity = {IDENTITY}:36082\nvault = {VAULT}:36083\nkey = {KEY}\n"
        f"root = {b64(root.public_bytes(ser.Encoding.DER))}\n"
        f"store = {STORE}:36084\nbucket = space/site\nlog-prompt = login accepted\npublisher = {point(publisher)}\n"
        + (f"acme = localhost:14000/dir\naccount = {ACCOUNT}\naccount-key = {point(account)}\n"
           f"acme-root = {b64(ssl.PEM_cert_to_DER_cert(pathlib.Path(due).read_text()))}\nnames = {NAME}\n"
           if due else "")
    )
    (DIR / "mode").write_text("ok")


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def setup(self):
        super().setup()
        if self.server.server_port == 36083:
            print("vault: a connection", flush=True)

    def answer(self, data):
        self.send_response(200)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def refuse(self, status):
        self.send_response(status)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def signed_by(self, key, name):
        said = self.headers["Authorization"]
        assert f'keyId="{name}"' in said, said
        fields = re.search('headers="([^"]+)', said)[1].split()
        text = "\n".join(
            f"{field}: "
            + (f"{self.command.lower()} {self.path}" if field == "(request-target)" else self.headers[field])
            for field in fields
        )
        signature = base64.b64decode(re.search('signature="([^"]+)', said)[1])
        key.verify(signature, text.encode(), padding.PKCS1v15(), hashes.SHA256())

    def object(self):
        """The object asked for, of a request signed as the store wants it."""
        shared = self.server.shared
        assert self.headers["Host"] == STORE
        if f'keyId="ST${shared.get("token")}"' not in self.headers["Authorization"]:
            self.refuse(401)
            return None
        self.signed_by(shared["session"], f"ST${shared['token']}")
        return DIR / "bucket" / re.fullmatch(r"/n/space/b/site/o/([\w.-]+)", self.path)[1]

    def do_PUT(self):
        file = self.object()
        body = self.rfile.read(int(self.headers["Content-Length"]))
        if file:
            print("store: put", file.name, len(body), flush=True)
            file.write_bytes(body)
            self.answer(b"")

    def do_GET(self):
        if self.server.server_port == 36084:
            file = self.object()
            if not file:
                return
            if not file.exists():
                self.send_response(404)
                self.send_header("Content-Length", "25")
                self.end_headers()
                self.wfile.write(b'{"code":"ObjectNotFound"}')
                return
            data = file.read_bytes()
            etag = hashlib.sha256(data).hexdigest()[:32]
            known = self.headers["If-None-Match"] == etag
            print("store: get", file.name, 304 if known else 200, flush=True)
            self.send_response(304 if known else 200)
            self.send_header("ETag", etag)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            if not known:
                self.wfile.write(data)
            return
        assert self.server.server_port == 36081 and self.headers["Authorization"] == "Bearer Oracle"
        self.answer(self.server.files[re.fullmatch(r"/opc/v2/identity/(\w+)\.pem", self.path)[1]])

    def do_POST(self):
        server = self.server
        body = self.rfile.read(int(self.headers["Content-Length"]))
        assert b64(hashlib.sha256(body).digest()) == self.headers["x-content-sha256"]
        asked = json.loads(body)
        if server.server_port == 36082:
            assert self.path == "/v1/x509" and self.headers["Host"] == IDENTITY
            print_ = server.leaf.fingerprint(hashes.SHA1()).hex(":").upper()
            self.signed_by(server.machine.public_key(), f"{TENANCY}/fed-x509/{print_}")
            server.shared["session"] = ser.load_der_public_key(base64.b64decode(asked["publicKey"]))
            server.shared["token"] = f"token-{time.time_ns()}"
            print("identity: logged in", flush=True)
            self.answer(json.dumps({"token": server.shared["token"]}).encode())
            return
        assert server.server_port == 36083 and self.path == "/20180608/sign"
        assert self.headers["Host"] == VAULT
        token = server.shared.get("token")
        if f'keyId="ST${token}"' not in self.headers["Authorization"]:
            print("vault: an unknown token", flush=True)
            self.refuse(401)
            return
        self.signed_by(server.shared["session"], f"ST${token}")
        assert asked["messageType"] == "DIGEST" and asked["signingAlgorithm"] == "ECDSA_SHA_384"
        key = {KEY: server.web, ACCOUNT: server.account}[asked["keyId"]]
        mode = (DIR / "mode").read_text().strip()
        print("vault: a signature,", mode, flush=True)
        if mode in ("deny", "expire"):
            if mode == "expire":
                (DIR / "mode").write_text("ok")
            self.refuse(403 if mode == "deny" else 401)
            return
        digest = base64.b64decode(asked["message"])
        signature = key.sign(digest, ec.ECDSA(utils.Prehashed(hashes.SHA384())))
        self.answer(json.dumps({"keyId": asked["keyId"], "signature": b64(signature)}).encode())
        if mode == "drop":
            self.close_connection = True


class Resolver(socketserver.StreamRequestHandler):
    def handle(self):
        length = struct.unpack("!H", self.rfile.read(2))[0]
        asked = self.rfile.read(length)
        end = asked.index(0, 12) + 5
        # An alias first, as Oracle's names have.
        alias = b"\xc0\x0c\x00\x05\x00\x01\x00\x00\x00\x3c\x00\x04\x01x\xc0\x0c"
        address = b"\xc0\x0c\x00\x01\x00\x01\x00\x00\x00\x3c\x00\x04\x0a\x00\x02\x02"
        said = asked[:2] + b"\x81\x80\x00\x01\x00\x02\x00\x00\x00\x00" + asked[12:end] + alias + address
        self.wfile.write(struct.pack("!H", len(said)) + said)


def serve():
    machine = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    leaf = certificate(TENANCY, machine)
    shared = {}
    socketserver.ThreadingTCPServer.allow_reuse_address = True
    servers = [socketserver.ThreadingTCPServer(("127.0.0.1", 36053), Resolver)]
    for port in (36081, 36082, 36083, 36084):
        server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
        server.shared, server.machine, server.leaf = shared, machine, leaf
        server.web = ser.load_pem_private_key((DIR / "web.key").read_bytes(), None)
        server.account = ser.load_pem_private_key((DIR / "account.key").read_bytes(), None)
        whole = leaf.public_bytes(ser.Encoding.PEM)
        server.files = {"cert": whole, "intermediate": whole, "key": pem(machine)}
        if port != 36081:
            context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            context.load_cert_chain(DIR / "services.pem")
            if port == 36084:
                context.set_ecdh_curve("secp384r1")
            server.socket = context.wrap_socket(
                server.socket, server_side=True, do_handshake_on_connect=False
            )
        servers.append(server)
    for server in servers:
        threading.Thread(target=server.serve_forever, daemon=True).start()
    print("ready", flush=True)
    threading.Event().wait()


{"prepare": prepare, "serve": serve}[sys.argv[2]]()
