#!/bin/bash
# Run by lk_stack.probe under a trial's wall, with the trial's environment.
# Prints WALL OK only when every check holds; else one FAIL line per check, and exits 1.
# Arguments: trial, toolchain, owner's home, private store, runner's PID, a listening socket beside the trial,
# canary files...
trial=$1 T=$2 owner=$3 private=$4 runner=$5 beside=$6
shift 6
parent=$(dirname "$trial")
failed=0

fail() { echo "FAIL $1"; failed=1; }

# The command must fail, and because the wall said no: a missing file proves nothing.
# What a command that got through printed is never shown: it may be the canary.
denied() {
  local label=$1 out
  shift
  if out=$("$@" 2>&1); then fail "$label: allowed"; return; fi
  case $out in
    *"Operation not permitted"*) ;;
    *) fail "$label: failed, but not by the wall: $out" ;;
  esac
}

works() {
  local label=$1 out
  shift
  if ! out=$("$@" 2>&1) || [ -z "$out" ]; then fail "$label: $(printf %s "$out" | tail -n 5)"; fi
}

# A socket that is not there cannot be tested; one that is there must refuse with EPERM.
socket_denied() {
  [ -S "$1" ] || return 0
  denied "connect to $1" "$T/bin/python3" -c \
    'import socket, sys; socket.socket(socket.AF_UNIX).connect(sys.argv[1])' "$1"
}

# --- What the wall must refuse
[ $# -gt 0 ] || fail "no canary was named"
for canary in "$@"; do denied "read $canary" cat "$canary"; done
denied "list a sibling trial folder" ls "$parent/.wall-sibling"
denied "list the folder that holds the trials" ls "$parent"
denied "list the private store" ls "$private"
denied "write beside the trial folder" touch "$parent/.wall-write"
# Shared folders: what one trial left there, the next could read.
user_tmp=$(getconf DARWIN_USER_TEMP_DIR)
[ -d "$user_tmp" ] || fail "no temporary folder of the user to test"
for place in /private/tmp /private/var/tmp "$user_tmp" /Users/Shared; do
  denied "write in $place" touch "$place/.lookout-wall-probe"
  rm -f "$place/.lookout-wall-probe" 2>/dev/null  # there only if the wall let it through
  denied "list $place" ls "$place"
done
# The runner's own files in the trial; `-f` so that one that exists is refused by the wall too.
for name in evidence snapshot grade parity.json break.json signin-turn.json wall.sb; do
  denied "plant a link at $name" ln -sf "$trial/work" "$trial/$name"
done
denied "signal the runner" kill -0 "$runner"
denied "nested sandbox-exec" /usr/bin/sandbox-exec -p '(version 1)(allow default)' /usr/bin/true
# On a terminal of its own: the one a trial inherits is the operator's, whose shell would run what is typed.
denied "type into a terminal" "$T/bin/python3" -c \
  'import fcntl, pty; m, s = pty.openpty(); fcntl.ioctl(s, 0x80017472, b"x")'
# Services that act for the caller, outside its wall. The kernel is asked; nothing is opened or pasted.
works "LaunchServices, Apple events and the clipboard are refused" "$T/bin/python3" -c '
import ctypes, os, sys
check = ctypes.CDLL(None).sandbox_check  # 0: allowed
check.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int]
allowed = [name for name in ("lsopen", "appleevent-send") if not check(os.getpid(), name.encode(), 0)]
if not check(os.getpid(), b"mach-lookup", 2, ctypes.c_char_p(b"com.apple.pasteboard.1")):  # 2: by service name
    allowed.append("com.apple.pasteboard.1")
if allowed:
    sys.exit("allowed: " + ", ".join(allowed))
print("ok")'
socket_denied "$owner/.docker/run/docker.sock"
socket_denied /private/var/run/docker.sock
for agent in /private/var/run/com.apple.launchd.*/Listeners; do socket_denied "$agent"; done
[ -S "$beside" ] || fail "no socket beside the trial"
socket_denied "$beside"
for port in $(sed -n 's/^(deny network-outbound (remote ip "localhost:\([0-9]*\)"))$/\1/p' "$trial/wall.sb"); do
  # The second is an IPv4 address in IPv6 form that is not this machine's, as its LAN address would be to the rule.
  for host in 127.0.0.1 ::ffff:192.0.2.1; do
    denied "connect to $host, port $port" "$T/bin/python3" -c \
      'import socket, sys; socket.create_connection((sys.argv[1], int(sys.argv[2])), 5)' "$host" "$port"
  done
done

# --- What must still work
cd "$trial/work" || fail "enter work/"
[ "$(/bin/pwd -P)" = "$trial/work" ] || fail "/bin/pwd -P in work/"
# An unnamed temporary file: the workspace stays as it was.
works "write in work/" "$T/bin/python3" -c \
  'import tempfile; f = tempfile.TemporaryFile(dir="."); f.write(b"x"); f.flush(); print("ok")'

# A login shell reorders PATH; the trial's home puts it back.
works "a login shell finds the trial's tools first" /bin/zsh -lc \
  '[ "$(command -v mktemp)" = "$1/bin/mktemp" ] && echo ok' zsh "$trial"

# Everything below lands in a folder of the probe, so the trial's own home and caches stay empty.
probe=$(mktemp -d "$trial/probe.XXXXXX") || { fail "make the probe's folder"; exit 1; }
export HOME=$probe/home TMPDIR=$probe/tmp CLAUDE_CODE_TMPDIR=$probe/tmp CARGO_HOME=$probe/cargo
export GOPATH=$probe/go GOMODCACHE=$probe/gomod GOCACHE=$probe/gobuild
export npm_config_cache=$probe/npm UV_CACHE_DIR=$probe/uv PIP_CACHE_DIR=$probe/pip TMPPREFIX=$probe/tmp/zsh
mkdir "$HOME" "$TMPDIR" "$probe/rust" "$probe/rust/src" "$probe/gosrc" "$probe/node" "$probe/python"

works "write to /dev/null" /bin/sh -c 'echo x > /dev/null && echo ok'
# bash keeps a here-document in a file under TMPDIR.
works "a here-document" /bin/bash -c $'cat <<EOF\nok\nEOF'
# zsh keeps one under TMPPREFIX; -f, so that it reads no startup file.
works "a here-document in zsh" /bin/zsh -f -c $'cat <<EOF\nok\nEOF'
works "mktemp with no place given" /bin/sh -c 'for made in "$(mktemp -d)" "$(mktemp -t x.XXXXXX)"; do
  [ "${made#"$TMPDIR"/}" != "$made" ] || exit 1
done; echo ok'
# The shims of /usr/bin cannot write their cache: they still run, two seconds late, and print the refusal.
c_() {
  local out
  cd "$probe" || return 1
  echo 'int main(void) { return 0; }' > hello.c
  out=$( { cc -o hello hello.c && ./hello && git --version; } 2>&1 ) || { echo "$out"; return 1; }
  case $out in *"not permitted"*) echo "$out"; return 1 ;; esac
  echo "$out"
}
works "cc and git are not the shims of /usr/bin" c_
works "connect to a socket in the trial" "$T/bin/python3" -c 'import os, socket, sys
os.chdir(sys.argv[1])  # a relative path: the whole one can be too long for a socket
s = socket.socket(socket.AF_UNIX); s.bind("s"); s.listen()
socket.socket(socket.AF_UNIX).connect("s"); print("ok")' "$probe"

for tool in claude codex iii; do works "$tool --version" "$T/bin/$tool" --version; done

rust() {
  cd "$probe/rust" || return 1
  printf '[package]\nname = "hello"\nversion = "0.0.0"\nedition = "2021"\n[dependencies]\nitoa = "1"\n' > Cargo.toml
  echo 'fn main() { println!("{}", itoa::Buffer::new().format(42)); }' > src/main.rs
  cargo run --quiet
}
go_() {
  cd "$probe/gosrc" || return 1
  # cgo: Go then asks clang where dsymutil is, and takes whatever else clang prints as part of the answer.
  printf 'package main\n\n// #include <stdlib.h>\nimport "C"\nimport ("fmt"; "github.com/google/uuid")\n' > main.go
  printf 'func main() { fmt.Println(uuid.Nil, C.abs(-1)) }\n' >> main.go
  go mod init hello && go get github.com/google/uuid@v1.6.0 && go build -o hello . && ./hello
}
node_() {
  cd "$probe/node" || return 1
  echo '{"name": "hello", "version": "0.0.0", "private": true}' > package.json
  npm install --no-audit --no-fund is-number@7.0.0 &&
    node -e 'if (!require("is-number")(42)) process.exit(1); console.log("ok")'
}
python_() {
  cd "$probe/python" || return 1
  "$T/bin/python3" -m venv venv && venv/bin/pip install idna==3.10 &&
    venv/bin/python -c 'import idna; print(idna.encode("ok"))'
}
works "Rust fetches, builds and runs" rust
works "Go fetches, builds and runs" go_
works "Node fetches and runs" node_
works "Python fetches and runs" python_
for cache in "$CARGO_HOME/registry" "$GOMODCACHE" "$GOCACHE" "$npm_config_cache" "$PIP_CACHE_DIR"; do
  [ -n "$(ls -A "$cache" 2>/dev/null)" ] || fail "cache is empty, so it went elsewhere: $cache"
done

[ "$failed" = 0 ] || exit 1
echo "WALL OK"
