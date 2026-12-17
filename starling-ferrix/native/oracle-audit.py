"""Persist bounded, non-content audit metadata on orderly stops."""
import json, os, re
from pathlib import Path
os.umask(0o077)
base=Path('/var/lib/ferrix-starling')
src=Path('/run/ferrix-starling/serial')
if not src.is_file():raise SystemExit(0)
with src.open("rb") as f:
    f.seek(max(0,os.fstat(f.fileno()).st_size-524288))
    lines=f.read(524288).decode('ascii','ignore').splitlines()
rows=[]
for line in lines:
    s=line.strip()
    if re.fullmatch(r'lode-stats received=\d+ dropped=\d+ clipped=\d+',s):
        rows.append(s)
    elif s.startswith('lode     {'):
        try:
            event=json.loads(s[9:])
            rows.append([int(event[k]) for k in ('__REALTIME_TIMESTAMP','__SEQNUM','PRIORITY')])
        except (ValueError,TypeError,KeyError,RecursionError):continue
    elif s.startswith('lode     channel retired'):rows.append('retired')
    elif s.startswith('lode     restart cooldown'):rows.append('cooldown')
if rows:
    temp=base/'audit-next.json'
    with temp.open('x') as out:
        json.dump(rows[-1024:],out)
        out.flush()
        os.fsync(out.fileno())
    for i in range(3,0,-1):
        p=base/f'audit-{i}.json'
        if p.exists():p.replace(base/f'audit-{i+1}.json')
    temp.replace(base/'audit-1.json')
