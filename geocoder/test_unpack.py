"""Exercise package installation with the same HTTP range contract used in production."""

import io
import json
import os
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch

import unpack


class InstallTest(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.volume = Path(scratch.name)
        self.root = self.volume / "snapshot"
        self.partial = self.volume / ".snapshot.partial"
        self.source = self.volume / "geocoder.tar"
        self.files = dict(zip(unpack.archive.paths("abc"), [b"abc\n", b"geodata", b"places", b"hsqsdata"]))
        with tarfile.open(self.source, "w") as tar:
            for name, body in self.files.items():
                member = tarfile.TarInfo(name)
                member.size = len(body)
                tar.addfile(member, io.BytesIO(body))
        self.info = unpack.archive.describe(self.source)
        self.url = "https://bucket.example/releases/geocoder/2026-12-23/geocoder.tar"

    def response(self, request, timeout):
        self.assertEqual(request.full_url, self.url)
        first, last = map(int, request.get_header("Range").removeprefix("bytes=").split("-"))
        raw = self.source.read_bytes()
        response = io.BytesIO(raw[first:last + 1])
        response.status = 206
        response.headers = {"Content-Range": f"bytes {first}-{last}/{len(raw)}"}
        return response

    def test_local_install_and_recheck(self):
        unpack.install(self.source, self.info, self.root)
        for name, content in self.files.items():
            self.assertEqual((self.root / name).read_bytes(), content)
        for name in ("areas.sqlite", "catalog.sqlite"):
            self.assertEqual((self.root / name).readlink(), Path("data") / name)
        # An existing tree may be serving. Never repair it in place.
        catalog = self.root / "catalog.sqfs"
        catalog.write_bytes(b"corrupt!")
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            unpack.install(self.source, self.info, self.root)
        self.assertEqual(catalog.read_bytes(), b"corrupt!")

    def test_interrupted_initialization_leaves_no_unusable_partial(self):
        with patch.object(Path, "write_text", side_effect=OSError("out of space")), self.assertRaises(OSError):
            unpack.install(self.source, self.info, self.root)
        self.assertFalse(self.partial.exists())
        unpack.install(self.source, self.info, self.root)
        self.assertTrue(self.root.exists())

    def test_restart_and_short_read_resume_from_actual_file_size(self):
        offsets = []
        catalog = self.info["members"]["catalog.sqfs"]

        def interrupted(request, timeout):
            response = self.response(request, timeout)
            start = int(request.get_header("Range").split("=")[1].split("-")[0])
            if start >= catalog["offset"]:
                offsets.append(start - catalog["offset"])
                if len(offsets) <= 2:
                    response.truncate(2)
            return response

        (self.volume / ".in-use").touch()
        with patch.object(unpack, "urlopen", interrupted), patch.object(unpack.time, "sleep"):
            with patch.object(unpack, "RETRIES", 1), self.assertRaises(EOFError):
                unpack.install(self.url, self.info, self.root)
            self.assertFalse(self.root.exists())
            self.assertEqual((self.partial / "catalog.sqfs").read_bytes(), b"hs")
            unpack.install(self.url, self.info, self.root)
        self.assertEqual(offsets, [0, 2, 4])
        self.assertFalse(self.partial.exists())
        with patch.object(unpack, "urlopen", side_effect=AssertionError("redownload")):
            unpack.install(self.url, self.info, self.root)
        self.assertTrue((self.volume / ".in-use").exists())

    def test_wrong_range_and_corrupt_payload_cannot_go_live(self):
        def full_response(request, timeout):
            result = self.response(request, timeout)
            result.status = 200
            return result

        with patch.object(unpack, "urlopen", full_response), self.assertRaisesRegex(ValueError, "206"):
            unpack.install(self.url, self.info, self.root)
        self.assertFalse(self.root.exists())
        (self.partial / "pack/CURRENT").write_bytes(b"bad\n")
        with self.assertRaisesRegex(ValueError, "SHA-256"):
            unpack.install(self.url, self.info, self.root)
        self.assertFalse(self.root.exists())
        self.assertFalse((self.partial / "pack/CURRENT").exists())

    def test_release_validation_precedes_volume_changes(self):
        release = {"kind": "geocoder", "date": "2026-12-23", "archive": self.info}
        env = {"GEOCODER_RELEASE": release["date"], "GEOCODER_RELEASES_URL": "https://bucket.example",
               "GEOCODER_VOLUME": str(self.volume)}
        for changes in ({"kind": "map"}, {"date": "2026-12-22"}, {"archive": None},
                        {"archive": dict(self.info, format="unsupported")},
                        {"archive": dict(self.info, generation="../bad")},
                        {"archive": dict(self.info, members={"../../x": {}})}):
            with self.subTest(changes=changes), patch.dict(os.environ, env), \
                    patch.object(unpack.subprocess, "check_output", return_value=json.dumps(release | changes)), \
                    self.assertRaises(ValueError):
                unpack.serve()
        self.assertEqual(list(self.volume.iterdir()), [self.source])

    def test_mount_then_serve_the_verified_snapshot(self):
        release = {"kind": "geocoder", "date": "2026-12-23", "archive": self.info}
        env = {"GEOCODER_RELEASE": release["date"], "GEOCODER_RELEASES_URL": "https://bucket.example/releases",
               "GEOCODER_VOLUME": str(self.volume)}
        with patch.dict(os.environ, env, clear=True), patch.object(unpack, "urlopen", self.response), \
                patch.object(unpack.subprocess, "check_output", return_value=json.dumps(release)), \
                patch.object(unpack.subprocess, "run") as mount, patch.object(os, "execlp") as serve:
            unpack.serve()
            mount.assert_called_once_with(["mount", "-t", "squashfs", "-o", "loop,ro,nodev,nosuid,noexec",
                                           self.root / "catalog.sqfs", self.root / "data"], check=True)
            serve.assert_called_once_with("cardinal-geocoder", "cardinal-geocoder", "serve",
                                          "--dir", str(self.root), "--bind", "0.0.0.0:3000")
