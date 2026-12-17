"""One maintenance session, pinned to the Oracle console host and VM."""
import sys,socket,base64,hashlib,time,re
from pathlib import Path
home=Path.home()/'.ssh'
sys.path.insert(0,str(home/'ferrix-direct-v1/hsm/serial-lib'))
import paramiko
cid,vm,hostpin=sys.argv[1:4]
assert cid.startswith('ocid1.instanceconsoleconnection.oc1.eu-frankfurt-1.')
assert vm.endswith('xlsxq')
def connect(stream,who,expected):
    t=paramiko.Transport(stream)
    t.start_client(timeout=15)
    server=t.get_remote_server_key()
    fingerprint='SHA256:'+base64.b64encode(hashlib.sha256(server.asbytes()).digest()).decode().strip('=')
    print(server.get_name(),fingerprint,flush=True)
    if expected!=fingerprint:raise SystemExit('unverified host key')
    t.auth_publickey(who,paramiko.RSAKey.from_private_key_file(str(home/'ferrix-hsm-console-1217')))
    return t
sock=socket.create_connection(('instance-console.eu-frankfurt-1.oci.oraclecloud.com',443),timeout=15)
outer=connect(sock,cid,hostpin)
channel=outer.open_channel('direct-tcpip',(vm,22),('127.0.0.1',0),timeout=10)
inner=connect(channel,vm,sys.argv[4] if len(sys.argv)>4 else hostpin)
c=inner.open_session()
c.get_pty(width=100,height=32)
c.invoke_shell()
print('Console ready',flush=True)
def watch(timeout,escape=False):
    end=time.monotonic()+timeout
    seen=''
    while time.monotonic()<end:
        if c.closed:raise SystemExit('disconnected')
        if c.recv_ready():
            raw=c.recv(65536)
            if not raw:break
            seen+=raw.decode('utf8','replace')
            if escape:
                for tag in ('UEFI firmware','BdsDxe','Boot Manager','Device Manager','Select Language','UEFI Interactive Shell','FERRIX-BOOT','Press ESC','Start PXE','Booting'):
                    if tag in seen and tag not in reported:
                        print(tag,flush=True)
                        reported.add(tag)
                if reported.intersection({'Boot Manager','Device Manager','Select Language','UEFI Interactive Shell','FERRIX-BOOT'}):break
        if escape:c.sendall(b'\x1b')
        time.sleep(0.045)
    out=re.sub(r'\x1b\[[0-9;?=><:]*[a-zA-Z]',' ',seen)
    out=re.sub('[^ -~]+',' ',out)
    if fingerprints:
        print(re.findall(r'SHA256:[a-zA-Z0-9+/]{43}[^ ]* [^ ]{1,100} \([A-Z0-9]+\)',out),flush=True)
    else:
        print(re.sub(' +',' ',out)[-1150:],flush=True)
reported=set()
for line in sys.stdin:
    line=line.strip()
    fingerprints=line=='fingerprints'
    if fingerprints:watch(4);continue
    if line=='exit':break
    if line=='menu':watch(170,True);continue
    if line=='read':watch(2);continue
    keys={'up':'\x1b[A','down':'\x1b[B','enter':'\r','esc':'\x1b'}
    if line in keys:c.sendall(keys[line].encode())
    elif line.startswith('type '):c.sendall((line[5:]+'\r').encode())
    else:continue
    watch(1)
inner.close()
outer.close()
