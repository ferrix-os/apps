#!/usr/bin/env python3
"""Sign a site for a running machine (src/store.rs has the format).

    publish.py key KEY.pem            make a publisher's key, and print the
                                      settings' `publisher` line for it
    publish.py sign KEY.pem SITE OUT  SITE's bundle, signed, as the object
                                      site.fgs, which belongs in the bucket

The machine looks there once a minute and serves the site from then on, over
every protocol. A site is as old as the moment it was signed: a machine takes
only a newer one than it has.
"""

import base64
import os
import pathlib
import struct
import sys
import tempfile
import time

from cryptography.hazmat.primitives import hashes, serialization as ser
from cryptography.hazmat.primitives.asymmetric import ec

from site_bundle import bundle

LARGEST = 1_000_000


def line(key):
    point = key.public_key().public_bytes(ser.Encoding.X962, ser.PublicFormat.UncompressedPoint)
    return "publisher = " + base64.b64encode(point).decode()


def make(path):
    key = ec.generate_private_key(ec.SECP384R1())
    whole = key.private_bytes(ser.Encoding.PEM, ser.PrivateFormat.PKCS8, ser.NoEncryption())
    with open(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "wb") as file:
        file.write(whole)
    print(line(key))


def sign(path, site, out):
    key = ser.load_pem_private_key(pathlib.Path(path).read_bytes(), None)
    with tempfile.TemporaryDirectory() as made:
        bundle(site, pathlib.Path(made) / "site.fgb")
        whole = (pathlib.Path(made) / "site.fgb").read_bytes()
    when = int(time.time())
    head = b"FGSITE1\n" + struct.pack("<Q", when)
    signature = key.sign(head + whole, ec.ECDSA(hashes.SHA384()))
    made = head + struct.pack("<H", len(signature)) + signature + whole
    if len(made) > LARGEST:
        sys.exit(f"the site is too large: {len(made)} bytes, at most {LARGEST}")
    pathlib.Path(out).write_bytes(made)
    print(f"{out}: {len(made)} bytes, published at {when}")


{"key": make, "sign": sign}[sys.argv[1]](*sys.argv[2:])
