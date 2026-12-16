"""Offline pack integrity check. Does not issue publication receipts."""
import hashlib
import json
import re
import sys
from pathlib import Path


def check(root, digest):
    root = Path(root).resolve(strict=True)
    if not re.fullmatch('[0-9a-f]{64}', digest):
        raise ValueError('invalid digest')
    raw = (root / 'manifests' / (digest + '.json')).read_bytes()
    if hashlib.sha256(raw).hexdigest() != digest:
        raise ValueError('manifest digest mismatch')
    data = json.loads(raw)
    seen = set()
    for entry in data['packs']:
        path = (root / entry['path']).resolve(strict=True)
        if not path.is_relative_to(root) or path in seen or not path.is_file():
            raise ValueError('invalid pack path')
        seen.add(path)
        with path.open('rb') as stream:
            actual = hashlib.file_digest(stream, 'sha256').hexdigest()
        if actual != entry['sha256'] or path.stat().st_size != entry['bytes']:
            raise ValueError('pack mismatch')
    if not seen:
        raise ValueError('empty inventory')
    return len(seen)


if __name__ == '__main__':
    print(check(*sys.argv[1:]), 'packs verified')
