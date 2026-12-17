#!/bin/bash
set -euo pipefail
umask 077
cd "$W/netport"
export TMPDIR=$PWD/tmp __CARGO_TESTS_ONLY_SRC_ROOT="$PWD/rust" RUSTC_BOOTSTRAP=1
export CARGO_TARGET_X86_64_FERRIX_NONE_RUSTFLAGS='-C relocation-model=static --cfg getrandom_backend="custom"'
export LIBSQLITE3_FLAGS="-DSQLITE_OS_OTHER=1 -USQLITE_ENABLE_LOAD_EXTENSION -DSQLITE_TEMP_STORE=3 -DSQLITE_MUTEX_NOOP -DSQLITE_OMIT_LOCALTIME"
export CFLAGS_x86_64_ferrix_none="-ffreestanding -fno-stack-protector -mno-red-zone -fno-pie -U_FORTIFY_SOURCE -D_GNU_SOURCE"
export CC_x86_64_ferrix_none=gcc AR_x86_64_ferrix_none=ar
export CARGO_TARGET_DIR="$PWD/full-fs-645c44b31f"
mkdir -p hsm tls-key
cp full/{Cargo.lock,build.rs,crypto.o,bridge.o,bundled.rs,rust-lld,volume.rs} hsm/
cp "$W/hsm-channel.rs" hsm/remote_key.rs
cp "$W/hsm-provider.rs" tls-key/lib.rs
cat >tls-key/Cargo.toml <<'EOF'
[workspace]
[package]
name="ferrix-tls-key"
edition="2024"
version="0.1.0"
[lib]
path="lib.rs"
[dependencies]
rustls={version="0.23",default-features=false,features=["std"]}
EOF
case "$1" in
 lab)
    if ! test -f "$W/oci-boot/voice.pem";then
      openssl req -new -x509 -newkey ec -pkeyopt ec_paramgen_curve:secp384r1 -nodes -days 7 -subj /CN=localhost -addext subjectAltName=DNS:localhost -addext basicConstraints=critical,CA:FALSE -keyout "$W/oci-boot/voice.key" -out "$W/oci-boot/voice.pem"
    fi
    cp "$W/oci-boot/voice.pem" hsm/
    ;;
 live) cp "$W/oci-boot/live/voice.pem" hsm/ ;;
 *) exit 2 ;;
esac
openssl x509 -in hsm/voice.pem -pubkey -noout |openssl pkey -pubin -outform DER >hsm/voice.der
python3 - <<'PY'
from pathlib import Path as P
import shutil,os
w=P(os.environ['W'])
src=w/'native-upstream'
dest=w/'hsm-upstream'
if not dest.exists():shutil.copytree(src,dest,symlinks=True)
dep='ferrix-tls-key={path="'+str(P('tls-key').resolve())+'"}\n'
for original,target in [(P('full/Cargo.toml'),P('hsm/Cargo.toml')),(src/'crates/gateway/Cargo.toml',dest/'crates/gateway/Cargo.toml')]:
    target.write_text(original.read_text().replace(str(src),str(dest)).replace('[dependencies]\n','[dependencies]\n'+dep,1))
p=P('crates/gateway/src/certs.rs')
s=(src/p).read_text()
a=s.index('    let identity = starling_crypto::identity::load_or_generate(cert, key)')
b=s.index('\n}',a)
(dest/p).write_text(s[:a]+'    let _ = (cert,key);\n    ferrix_tls_key::load()'+s[b:])
s='#![no_main]\n#![feature(ferrix_net)]\n'+(P(os.environ['BASE'])/'baseline/crates/starling/src/main.rs').read_text()+(w/'release-entry.rs').read_text()
a=s.index('    let data=std::path::Path::new("starling-data");')
b=s.index('    install_bundled();',a)
P('hsm/main.rs').write_text(s[:a]+'    if remote_key::install(link.clone()).is_err(){return 5}\n'+s[b:]+'\nmod remote_key;\n')
P('hsm/wire.rs').write_text(P('full/wire.rs').read_text().replace('match b[0] {','match b[0] {\n                9 => crate::remote_key::receive(id,&b[5..n]),'))
P('hsm/gateway-ready.rs').write_text(P('full/gateway-ready.rs').read_text().replace('std::fs::read("starling-data/cert.pem")?','include_bytes!("voice.pem").to_vec()'))
PY
WASMTIME_DEBUG_BINDGEN=1 cargo rustc --offline --bin starling -j5 --manifest-path hsm/Cargo.toml --release -Zbuild-std=std,panic_abort -Zbuild-std-features=compiler-builtins-mem -Zjson-target-spec --target "$PWD/x86_64-ferrix-none.json" -- -C linker="$PWD/hsm/rust-lld"
python3 "$W/hsm-elf.py" "$CARGO_TARGET_DIR/x86_64-ferrix-none/release/starling" "$W/oci-boot/$1/native-app"
