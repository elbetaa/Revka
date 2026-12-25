#!/usr/bin/env python3
"""Writes THIRD-PARTY-NOTICES.txt: the licence of everything built into Revka.exe.

Run from the repo root after a build (needs cargo): python dev/notices.py
The Rust libraries come from `cargo metadata` (only what goes into the Windows exe), with each
library's own licence files; identical texts are written once, with every library that uses them.
"""
import json, os, pathlib, subprocess, sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
APP = ROOT / 'slint-preview'
OUT = ROOT / 'THIRD-PARTY-NOTICES.txt'

meta = json.loads(subprocess.run(
    ['cargo', 'metadata', '--format-version', '1', '--filter-platform', 'x86_64-pc-windows-msvc'],
    cwd=APP, capture_output=True, check=True).stdout.decode('utf-8'))
nodes = {n['id']: n for n in meta['resolve']['nodes']}
pkgs = {p['id']: p for p in meta['packages']}
root = meta['resolve']['root']
seen, todo = set(), [root]
while todo:
    i = todo.pop()
    if i in seen:
        continue
    seen.add(i)
    for d in nodes[i]['deps']:
        if any(k['kind'] is None for k in d['dep_kinds']):
            todo.append(d['pkg'])
seen.discard(root)

LIC_NAMES = ('license', 'licence', 'copying', 'notice', 'copyright', 'unlicense')

def licence_files(p):
    d = pathlib.Path(p['manifest_path']).parent
    files = []
    for f in sorted(d.iterdir()):
        if f.is_file() and f.name.lower().startswith(LIC_NAMES):
            files.append(f)
    lic_dir = d / 'LICENSES'
    if lic_dir.is_dir():
        files += sorted(f for f in lic_dir.iterdir() if f.is_file())
    if p.get('license_file'):
        f = d / p['license_file']
        if f.is_file() and f not in files:
            files.append(f)
    return files

texts = {}      # text -> [crate names]
missing = []
for i in sorted(seen, key=lambda i: (pkgs[i]['name'], pkgs[i]['version'])):
    p = pkgs[i]
    name = f"{p['name']} {p['version']} ({p.get('license') or 'licence not stated'})"
    files = licence_files(p)
    if not files:
        missing.append(name + (' by ' + ', '.join(p['authors']) if p.get('authors') else ''))
        continue
    for f in files:
        t = f.read_text(encoding='utf-8', errors='replace').replace('\r\n', '\n').strip()
        if t:
            texts.setdefault(t, []).append(name)

def section(title, body):
    return f"{'=' * 78}\n{title}\n{'=' * 78}\n\n{body.strip()}\n\n"

out = ["Third-party notices for Revka\n\n"
       "Revka itself is under the MIT licence (LICENSE). It includes the software below, each under\n"
       "its own licence. The two separate programs in the tools folder (Intel PresentMon and\n"
       "HeadsetControl) have their licences next to them there.\n\n"]

res = APP / 'res'
extra = [
    ('Lucide icons (ui/icons), ISC licence; part from Feather, MIT licence',
     (APP / 'ui/icons/LICENSE-lucide.txt').read_text(encoding='utf-8')),
    ('PawnIO modules (namazso/PawnIO.Modules 0.2.11, built into Revka.exe unchanged), LGPL-2.1\n'
     'Source: https://github.com/namazso/PawnIO.Modules/tree/0.2.11',
     (res / 'pawnio/COPYING').read_text(encoding='utf-8')),
    ('SnapForge (Replay follows its recorder), MIT licence\nhttps://github.com/zheerkhalid/snapforge',
     (ROOT / 'dev/licences/snapforge.txt').read_text(encoding='utf-8')),
    ('rustyfiles (the Solid look\'s colours), MIT licence\nhttps://github.com/gelenmedya/rustyfiles',
     (ROOT / 'dev/licences/rustyfiles.txt').read_text(encoding='utf-8')),
    ('WinUtil and Win11Debloat (tweaks, app labels, the empty Start layout), MIT licence',
     (res / 'tweaks/CREDITS.md').read_text(encoding='utf-8')),
]
for title, body in extra:
    out.append(section(title, body))

out.append(f"{'#' * 78}\nRust libraries built into Revka.exe ({len(seen)})\n{'#' * 78}\n\n")
for t, names in sorted(texts.items(), key=lambda kv: kv[1][0]):
    out.append(section('Used by: ' + ', '.join(sorted(set(names))), t))
if missing:
    # The standard texts of the licences they state (MIT and Apache-2.0), from libraries that ship them.
    std = {}
    for i in seen:
        for f in licence_files(pkgs[i]):
            n = f.name.upper()
            if 'APACHE' in n and 'apache' not in std:
                std['apache'] = f.read_text(encoding='utf-8', errors='replace')
    mit = ('Copyright (c) the authors named above\n\n'
           + (ROOT / 'LICENSE').read_text(encoding='utf-8').split('\n', 3)[3].strip())
    out.append(section('Libraries with no licence file of their own (licence as stated by each, '
                       'standard texts below)', '\n'.join(missing)))
    out.append(section('MIT licence (standard text)', mit))
    if 'apache' in std:
        out.append(section('Apache License 2.0 (standard text)', std['apache']))

OUT.write_text(''.join(out), encoding='utf-8', newline='\n')
print(f'{OUT.name}: {len(seen)} libraries, {len(texts)} distinct texts, {len(missing)} without a file, '
      f'{OUT.stat().st_size // 1024} KB')
