import importlib.util
import io
from pathlib import Path
import tarfile
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location('package', ROOT/'scripts/package.py')
package = importlib.util.module_from_spec(spec)
spec.loader.exec_module(package)

class PackageTests(unittest.TestCase):
    def test_rejects_unlisted_corrupt_and_unsafe_members(self):
        import hashlib
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)/'candidate.tar.gz'
            content = b'candidate'
            sums = f'{hashlib.sha256(content).hexdigest()}  binary\n'.encode()
            def write(entries):
                with tarfile.open(path, 'w:gz') as archive:
                    for name, data in entries:
                        info = tarfile.TarInfo(name)
                        info.size = len(data)
                        archive.addfile(info, io.BytesIO(data))
            entries = [('root/binary', content), ('root/SHA256SUMS', sums)]
            write(entries)
            package.verify(path)
            for invalid in [entries+[('root/secret.env', b'private')], [('root/binary', b'corrupt'),entries[1]], entries+[('root/../escape', b'bad')], entries+[entries[0]]]:
                write(invalid)
                with self.assertRaises(ValueError):
                    package.verify(path)
