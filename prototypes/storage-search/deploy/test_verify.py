import hashlib
import json
import tempfile
import unittest
from pathlib import Path
from verify import check


class Integrity(unittest.TestCase):
    def test_verify(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'manifests').mkdir()
            pack = root / 'a'
            pack.write_bytes(b'abc')
            entry = dict(path='a', bytes=3, sha256=hashlib.sha256(b'abc').hexdigest())

            def manifest(entries):
                raw = json.dumps(dict(packs=entries)).encode()
                digest = hashlib.sha256(raw).hexdigest()
                (root / 'manifests' / (digest + '.json')).write_bytes(raw)
                return digest

            digest = manifest([entry])
            self.assertEqual(check(root, digest), 1)
            for invalid in (manifest([]), manifest([entry, entry]), '../x'):
                with self.assertRaises(ValueError):
                    check(root, invalid)
            pack.write_bytes(b'bad')
            with self.assertRaises(ValueError):
                check(root, digest)
            (root / 'manifests' / (digest + '.json')).write_bytes(b'{}')
            with self.assertRaises(ValueError):
                check(root, digest)
