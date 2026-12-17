import runpy
from pathlib import Path
from unittest.mock import patch, Mock

e=runpy.run_path(str(Path(__file__).with_name("oracle-edge.py")))
a,b="192.0.2.1","192.0.2.2"
streams=e['streams']
streams.update(dict.fromkeys(range(8),a))
assert not e["admit"](a,0) and e["admit"](b,0)
streams.clear()
assert all(e["admit"](a,0) for _ in range(12))
assert not e["admit"](a,0) and e["admit"](a,.5)
v=e["Voice"]()
v.loop=Mock()
with patch("socket.socket",side_effect=lambda *x:Mock()),patch("time.monotonic",return_value=1):
    for i in range(17):
        v.datagram_received(b"x",(a,i))
    v.datagram_received(b"x",(b,0))
    assert len(e["flows"])==17 and (a,16) not in e["flows"] and (b,0) in e["flows"]
    assert not e['budgets'][a].bytes.take(1,524288)
    assert not e['budgets'][a].packets.take(1,1600)
with patch("time.monotonic",return_value=95):
    v.expire()
assert not e["flows"] and not e["budgets"]
print("PASS TCP/UDP limits, independent IPs, refill and expiry")
