#!/usr/bin/env bash
# h2spec against the plaintext HTTP/2 served on loopback port $1, behind a TLS
# of openssl's: `H2SPEC=$PWD/tests/h2spec.sh cargo test -p ferrgate-http --lib
# h2_spec -- --ignored`. h2spec from its own image (summerwind/h2spec), or
# H2SPEC_BIN.
set -eu
made=$(mktemp -d)
trap 'kill $front 2>/dev/null; rm -rf "$made"' EXIT
openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj /CN=localhost -keyout "$made/key" -out "$made/cert" 2>/dev/null
python3 - "$1" "$made" <<'P' > "$made/port" &
import asyncio, ssl, sys
back, made = int(sys.argv[1]), sys.argv[2]
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(made + "/cert", made + "/key")
context.set_alpn_protocols(["h2"])
async def pump(reader, writer):
    try:
        while data := await reader.read(65536):
            writer.write(data)
            await writer.drain()
    except (ConnectionError, ssl.SSLError):
        pass
    finally:
        writer.close()
async def visit(reader, writer):
    inside = await asyncio.open_connection("127.0.0.1", back)
    await asyncio.gather(pump(reader, inside[1]), pump(inside[0], writer))
async def main():
    server = await asyncio.start_server(visit, "127.0.0.1", 0, ssl=context)
    print(server.sockets[0].getsockname()[1], flush=True)
    await server.serve_forever()
asyncio.run(main())
P
front=$!
for _ in $(seq 50); do [ -s "$made/port" ] && break; sleep 0.1; done
run=${H2SPEC_BIN:-docker run --rm --network host summerwind/h2spec:2.6.0}
$run --strict -t -k -h localhost -p "$(cat "$made/port")" -o 3
