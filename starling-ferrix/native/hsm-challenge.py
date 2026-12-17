"""Temporary HTTP-01 responder for this certificate only, during maintenance."""
from http.server import BaseHTTPRequestHandler,ThreadingHTTPServer
import re,time,socket
from pathlib import Path
lines=Path('direct-tokens.txt').read_text('ascii').splitlines()
assert __debug__ and 1<=len(lines)<=2
assert all(re.fullmatch('[a-zA-Z0-9_-]+[.][a-zA-Z0-9_-]+',line) for line in lines)
routes={'/.well-known/acme-challenge/'+line.split('.')[0]:line.encode() for line in lines}
class Challenge(BaseHTTPRequestHandler):
    def log_message(self,*args):pass
    def do_GET(self):
        if self.headers.get('Host') not in ('demo.ferrix-os.org','container.demo.ferrix-os.org') or self.path not in routes:
            self.send_error(404)
            return
        body=routes[self.path]
        self.send_response(200)
        self.send_header('Content-Type','text/plain')
        self.send_header('Content-Length',str(len(body)))
        self.end_headers()
        self.wfile.write(body)
with ThreadingHTTPServer(('0.0.0.0',80),Challenge) as server:
    server.timeout=2
    end=time.monotonic()+360
    while time.monotonic()<end:server.handle_request()
