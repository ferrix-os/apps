#!/usr/bin/env python3
"""Write a few seeds for ferrgate's fuzz targets into corpus/<target>/,
which .gitignore keeps out of the repository (Ferrix's fuzz warden: corpora
small and out of the tree). Run from ferrgate/fuzz/ before a first campaign:

    python3 seeds.py
"""

import pathlib

HERE = pathlib.Path(__file__).resolve().parent

RESPONSES = [
    b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Type: text/plain\r\n\r\nhello",
    b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 103 Early Hints\r\nLink: </a>\r\n\r\n"
    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3;x=1\r\nabc\r\n0\r\nT: v\r\n\r\n",
    b"HTTP/1.1 200 OK\r\nConnection: close, x-a\r\nX-A: 1\r\n\r\nto the end",
    b"HTTP/1.1 304 Not Modified\r\nETag: \"x\"\r\n\r\n",
    b"HTTP/1.1 204 No Content\r\n\r\ntrailing",
    b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nTransfer-Encoding: chunked\r\n\r\n",
    b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\n",
    b"HTTP/1.1 200 OK\r\nServer: nginx\r\nX-Powered-By: PHP\r\nContent-Length: 0\r\n\r\n",
]


def main() -> None:
    for target, flags in (("fg_h1_response", [0x00, 0x01, 0x0e]), ("fg_proxy_exchange", [0x00, 0x13, 0x86])):
        directory = HERE / "corpus" / target
        directory.mkdir(parents=True, exist_ok=True)
        for index, response in enumerate(RESPONSES):
            for flag in flags:
                (directory / f"seed-{index}-{flag:02x}").write_bytes(bytes([flag]) + response)
    directory = HERE / "corpus" / "fg_qpack"
    directory.mkdir(parents=True, exist_ok=True)
    for index, wire in enumerate([
        b"\0\0\x51\x0b/index.html",
        b"\0\0\xd1\xd7\xc1\x50\x8c\xf1\xe3\xc2\xe5\xf2\x3a\x6b\xa0\xab\x90\xf4\xff",
        b"\0\0\x7f\x45\x03key",
        b"\0\0\x21x\x01y",
        b"\0\0\xff\x23",
        b"\x03\x81\x10\x11",
    ]):
        (directory / f"seed-{index}").write_bytes(b"\x03" + wire)
    directory = HERE / "corpus" / "fg_h3_frames"
    directory.mkdir(parents=True, exist_ok=True)
    for index, (mode, wire) in enumerate([
        (0, b"\0\x04\x04\x01\x00\x07\x00\x07\x01\x03"),
        (0, b"\x03\x40\x7f\x80\x01"),
        (1, b"\x01\x08\x00\x00\xd1\xd7\xc1\x50\x01x\x00\x02ok"),
        (1, b"\x21\x01x\x01\x03\x00\x00\x10"),
        (2, b"\x01\x03\x00\x00\xd8\x01\x03\x00\x00\xd9\x00\x03abc\x01\x02\x00\x00"),
    ]):
        (directory / f"seed-{index}").write_bytes(bytes([mode, 3]) + wire)
    print("seeds written under", HERE / "corpus")


if __name__ == "__main__":
    main()
