"""Remove symbol tables without relocating any load segments."""
from pathlib import Path
import struct,sys
data=bytearray(Path(sys.argv[1]).read_bytes())
assert data[:6]==b'\x7fELF\x02\x01'
assert struct.unpack_from('<Q',data,32)==(64,)
assert struct.unpack_from('<HH',data,54)==(56,3)
end=0
for i in range(3):
    typ,flags,pos,addr,phys,n,size,align=struct.unpack_from('<II6Q',data,64+56*i)
    assert typ==1 and flags in (5,4,6) and n<=size and pos+n<=len(data)
    end=max(end,pos+n)
data[40:48]=bytes(8)
data[58:64]=bytes(6)
Path(sys.argv[2]).write_bytes(data[:end])
