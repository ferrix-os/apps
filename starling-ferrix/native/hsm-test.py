"""Reuse the private direct boot harness, substituting only public identities."""
from pathlib import Path
s=Path('vault-boot-test.py').read_text()
s=s.replace("subprocess.run([fixture,'vault-mock.py','seal'],check=True)","")
s=s.replace("shutil.copy(v/'lab/signer-ready',bins/'signer')","shutil.copy(v/'lab/signer',bins/'signer')\nshutil.copy(v/'lab/native-app',bins/'native-app')")
s=s.replace("'vault-mock.py','invalid' if bad else 'valid'","'hsm-mock.py',sys.argv[1] if len(sys.argv)>1 else 'valid'")
s=s.replace("        wait_for('OCI-VAULT-READY')","")
a=s.index('    if bad:')
b=s.index('    exec(compile(src',a)
s=s[:a]+'''    a=src.index('        # Read only the public certificate')
    b=src.index('        cert=Path(scratch.name)',a)
    src=src[:a]+"        certificate=(work/'oci-boot/voice.pem').read_bytes()\\n"+src[b:]
    if len(sys.argv)>1:
        a=src.index('        check_web()')
        src=src[:a]+"""        import ssl,socket
        time.sleep(7)
        if sys.argv[1]=='deny-voice':
            assert 'STARLING-LOGIN' not in log.read_text(errors='replace')
        else:
            wait_for('STARLING-LOGIN')
            try:check_web()
            except Exception: pass
            else:raise AssertionError('unexpected private-key fallback')
    finally:
        vm.terminate()
        vm.wait()
"""
''' +s[b:]
s=s.replace("    server.wait()","    server.wait()\n    seen=server.stdout.read().splitlines()\n    print('HSM requests',seen.count(b'requested web'),seen.count(b'requested voice'))")
exec(compile(s,'hsm-test','exec'))
assert b'requested voice' in seen
if 'deny-voice' not in sys.argv:assert b'requested web' in seen
