"""Exercise planet build safeguards without downloading or indexing data."""

import gzip
import io
import json
from pathlib import Path
import sqlite3
import sys
import tempfile
import unittest
from unittest.mock import patch

import package
import planet


class PlanetTest(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.inputs = [self.root / name for name in ["raw.pbf", "patched.pbf", "wof.db", "qrank.csv.gz"]]
        raw, patched, wof, qrank = self.inputs
        for path in (raw, patched):
            path.write_bytes(b"pbf")
        db = sqlite3.connect(wof)
        db.executescript("CREATE TABLE place(source); INSERT INTO place VALUES('wof')")
        db.close()
        qrank.write_bytes(gzip.compress(b"Entity,QRank\nQ1,123\n"))
        self.options = {"osmosis_replication_timestamp": "2026-11-09T01:00:03Z",
                        "pbf_optional_feature_0": "LocationsOnWays"}
        self.args = ["planet.py", "--og-pbf", str(raw), "--pbf", str(patched), "--wof-db", str(wof),
                     "--dir", str(self.root / "build"), "--output", str(self.root / "planet.tar")]

    def test_qrank_required_and_forwarded_to_og(self):
        with patch.object(sys, "argv", self.args), patch("sys.stderr", new=io.StringIO()) as error, \
                self.assertRaises(SystemExit):
            planet.main()
        self.assertIn("--qrank", error.getvalue())
        with patch.object(sys, "argv", self.args + ["--qrank", str(self.inputs[-1])]), \
                patch.object(planet.shutil, "which", return_value="tool"), \
                patch.object(planet, "header", return_value=self.options), \
                patch.object(planet, "run") as run, patch.object(planet, "package") as pack, \
                patch.dict(planet.os.environ):
            planet.main()
        wof = self.root / "build/wof.json"
        run.assert_any_call("wof_service", "--db", self.inputs[2], "--export", wof)
        build = run.call_args.args
        for option, path in zip(("--og-pbf", "--pbf", "--wof", "--qrank"),
                                (self.inputs[0], self.inputs[1], wof, self.inputs[3])):
            self.assertEqual(build[build.index(option) + 1], path)
        pack.assert_called_once_with(self.root / "build", self.root / "planet.tar", 3)

    def test_bad_inputs_stop_before_export(self):
        for options, message in [({}, "timestamp"), ({"osmosis_replication_timestamp": "other"}, "timestamp"),
                                 ({"osmosis_replication_timestamp": self.options["osmosis_replication_timestamp"]},
                                  "LocationsOnWays")]:
            with patch.object(planet, "header", side_effect=[self.options, options]), \
                    self.assertRaisesRegex(ValueError, message):
                planet.check_inputs(*self.inputs)
        for body in (b"Entity,QRank\n", b"<html>failed</html>"):
            self.inputs[-1].write_bytes(body)
            with self.assertRaisesRegex(ValueError, "QRank"):
                planet.check_inputs(*self.inputs)

    def test_packaging_requires_evidence_of_ranked_places(self):
        gen = self.root / "pack/generations/test"
        (gen / "audit").mkdir(parents=True)
        (self.root / "pack/CURRENT").write_text("test")
        report = gen / "audit/build-report.json"
        with self.assertRaisesRegex(ValueError, "cannot verify QRank"):
            package.package(self.root, self.root / "planet.tar", 3)
        for qrank in (None, {"items": 10, "ranked_places": 0}):
            report.write_text(json.dumps({"qrank": qrank}))
            with self.assertRaisesRegex(ValueError, "QRank"):
                package.package(self.root, self.root / "planet.tar", 3)
        report.write_text(json.dumps({"qrank": {"items": 10, "ranked_places": 4}}))
        package.check_qrank(gen)
