"""Oracle NAT ingress for Starling only. Preserve the guest's loopback sandbox."""
import asyncio
import socket
import time

LISTEN = ("10.0.0.135", 64738)
TARGET = ("127.0.0.1", 64738)
streams = {}
budgets = {}


class Bucket:
    def __init__(self, burst, rate, now):
        self.tokens = self.burst = burst
        self.rate = rate
        self.last = now

    def take(self, now, cost=1):
        self.tokens = min(self.burst, self.tokens + (now - self.last) * self.rate)
        self.last = now
        if self.tokens < cost:
            return False
        self.tokens -= cost
        return True


class Budget:
    def __init__(self, now):
        self.last = now
        self.connections = Bucket(12, 2, now)
        self.sessions = Bucket(24, 4, now)
        self.packets = Bucket(1600, 800, now)
        self.bytes = Bucket(524288, 262144, now)


def budget(ip, now):
    if ip not in budgets:
        if len(budgets) >= 1024:
            return None
        budgets[ip] = Budget(now)
    b = budgets[ip]
    b.last = now
    return b


def admit(ip, now):
    if len(streams) >= 64 or list(streams.values()).count(ip) >= 8:
        return False
    b = budget(ip, now)
    return b is not None and b.connections.take(now)
flows = {}


async def pump(reader, writer):
    while data := await asyncio.wait_for(reader.read(16384), 300):
        writer.write(data)
        await asyncio.wait_for(writer.drain(), 15)


async def client(reader, writer):
    addr = writer.get_extra_info("peername")
    if not addr or not admit(addr[0], time.monotonic()):
        writer.close()
        return
    streams[writer] = addr[0]
    upstream = None
    tasks = set()
    try:
        peer, upstream = await asyncio.wait_for(asyncio.open_connection(*TARGET), 5)
        tasks = {asyncio.create_task(pump(reader, upstream)),
                 asyncio.create_task(pump(peer, writer))}
        await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
    except (OSError, asyncio.TimeoutError):
        pass
    finally:
        streams.pop(writer, None)
        writer.close()
        if upstream:
            upstream.close()
        for task in tasks:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)


class Voice(asyncio.DatagramProtocol):
    def connection_made(self, transport):
        self.transport = transport
        self.loop = asyncio.get_running_loop()
        self.expire()

    def expire(self):
        for ip, b in list(budgets.items()):
            if time.monotonic() - b.last > 90:
                del budgets[ip]
        for addr, (sock, last) in list(flows.items()):
            if time.monotonic() - last > 60:
                self.loop.remove_reader(sock)
                sock.close()
                del flows[addr]
        self.loop.call_later(5, self.expire)

    def reply(self, sock, addr):
        try:
            data = sock.recv(4097)
            if 0 < len(data) <= 4096:
                self.transport.sendto(data, addr)
        except OSError:
            pass

    def datagram_received(self, data, addr):
        if not 0 < len(data) <= 4096:
            return
        now = time.monotonic()
        b = budget(addr[0], now)
        if b is None or not b.packets.take(now) or not b.bytes.take(now, len(data)):
            return
        if addr in flows:
            sock = flows[addr][0]
        elif (len(flows) < 256 and b.sessions.take(now)
              and sum(a[0] == addr[0] for a in flows) < 16):
            sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
            sock.setblocking(False)
            sock.connect(TARGET)
            self.loop.add_reader(sock, self.reply, sock, addr)
        else:
            return
        flows[addr] = sock, time.monotonic()
        try:
            sock.send(data)
        except OSError:
            pass


async def main():
    await asyncio.get_running_loop().create_datagram_endpoint(Voice, local_addr=LISTEN)
    async with await asyncio.start_server(client, *LISTEN) as server:
        await server.serve_forever()


if __name__ == "__main__":
    asyncio.run(main())
