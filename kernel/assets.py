#!/usr/bin/env python3
"""取得と検証、カスタムセクションの取り出し。

assets.py fetch <pins.toml の名前> <保存先>
assets.py section <wasm> <セクション名> <保存先>
"""

import hashlib
import os
import sys
import tomllib
import urllib.request
from pathlib import Path


def fetch(name, dest):
    pin = tomllib.loads(Path(__file__).with_name("pins.toml").read_text())[name]
    dest = Path(dest)
    if not dest.exists() or hashlib.sha256(dest.read_bytes()).hexdigest() != pin["sha256"]:
        with urllib.request.urlopen(pin["url"], timeout=60) as response:
            data = response.read()
        actual = hashlib.sha256(data).hexdigest()
        if actual != pin["sha256"]:
            sys.exit(f"{name}: SHA-256 が違う (期待: {pin['sha256']}, 実際: {actual})")
        # 検証を通ったものだけを、途中で止まっても壊れない形で置く
        partial = dest.with_name(dest.name + ".partial")
        partial.write_bytes(data)
        os.replace(partial, dest)
    print(f"{name} {pin['version']}: SHA-256 OK")


def leb128(data, pos):
    value = shift = 0
    while True:
        byte = data[pos]
        pos += 1
        value |= (byte & 0x7F) << shift
        shift += 7
        if byte < 0x80:
            return value, pos


def section(wasm, name, dest):
    data = Path(wasm).read_bytes()
    if data[:8] != b"\0asm\x01\0\0\0":
        sys.exit(f"{wasm}: wasm ではない")
    found = []
    pos = 8
    while pos < len(data):
        kind = data[pos]
        size, start = leb128(data, pos + 1)
        pos = start + size
        if pos > len(data):
            sys.exit(f"{wasm}: セクションがファイルの終わりを超えている")
        if kind == 0:
            length, body = leb128(data, start)
            if data[body : body + length] == name.encode():
                found.append(data[body + length : pos])
    if len(found) != 1 or not found[0]:
        sys.exit(f"{wasm}: 空でない {name} がちょうど 1 つ必要 (実際: {len(found)})")
    Path(dest).write_bytes(found[0])


commands = {"fetch": (fetch, 2), "section": (section, 3)}
command, count = commands.get(sys.argv[1] if len(sys.argv) > 1 else "", (None, 0))
if command is None or len(sys.argv) != count + 2:
    sys.exit(__doc__)
command(*sys.argv[2:])
