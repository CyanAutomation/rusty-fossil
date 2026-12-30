import datetime
import pathlib
import shutil
import subprocess
import tempfile
import unittest


CHECK = pathlib.Path(__file__).with_name("check-private-fixture-tls.sh")


def openssl(directory, *args):
    result = subprocess.run(["openssl", *args], cwd=directory, capture_output=True, text=True)
    if result.returncode:
        raise RuntimeError(result.stderr)


class FixtureTlsTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.temp.cleanup)
        cls.directory = pathlib.Path(cls.temp.name)
        openssl(cls.directory, "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
                "-subj", "/CN=test-ca", "-keyout", "ca.key", "-out", "ca.pem")
        openssl(cls.directory, "req", "-new", "-newkey", "rsa:2048", "-nodes",
                "-subj", "/CN=soyuz-fixture.test", "-keyout", "leaf.key", "-out", "leaf.csr")
        (cls.directory / "index").touch()
        (cls.directory / "serial").write_text("01\n")
        (cls.directory / "ca.cnf").write_text("""[ca]
default_ca=local
[local]
database=index
serial=serial
new_certs_dir=.
certificate=ca.pem
private_key=ca.key
default_md=sha256
policy=policy
unique_subject=no
[policy]
commonName=supplied
""")
        now = datetime.datetime.now(datetime.timezone.utc)
        for name, start, end in (("valid", now - datetime.timedelta(minutes=1), now + datetime.timedelta(hours=12)),
                                 ("expired", now - datetime.timedelta(days=2), now - datetime.timedelta(days=1)),
                                 ("short", now - datetime.timedelta(minutes=1), now + datetime.timedelta(minutes=20)),
                                 ("future", now + datetime.timedelta(hours=2), now + datetime.timedelta(hours=12))):
            openssl(cls.directory, "ca", "-batch", "-notext", "-config", "ca.cnf", "-in", "leaf.csr",
                    "-startdate", start.strftime("%y%m%d%H%M%SZ"), "-enddate", end.strftime("%y%m%d%H%M%SZ"),
                    "-out", name + ".pem")

    def check_leaf(self, name):
        (self.directory / "server.pem").write_bytes((self.directory / (name + ".pem")).read_bytes())
        return subprocess.run(["bash", str(CHECK), str(self.directory)], text=True, capture_output=True)

    def test_valid_chain_with_sufficient_time(self):
        self.assertEqual(self.check_leaf("valid").returncode, 0)

    def test_expired_leaf_is_rejected(self):
        result = self.check_leaf("expired")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("certificate", result.stderr.lower())

    def test_insufficient_remaining_lifetime_is_rejected(self):
        result = self.check_leaf("short")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("certificate", result.stderr.lower())

    def test_not_yet_valid_leaf_is_rejected(self):
        result = self.check_leaf("future")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("chain", result.stderr.lower())

    def test_short_lived_ca_is_rejected(self):
        with tempfile.TemporaryDirectory() as temp:
            directory = pathlib.Path(temp)
            shutil.copyfile(self.directory / "short.pem", directory / "ca.pem")
            shutil.copyfile(self.directory / "valid.pem", directory / "server.pem")
            result = subprocess.run(["bash", str(CHECK), str(directory)], text=True, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("certificate", result.stderr.lower())


if __name__ == "__main__":
    unittest.main()
