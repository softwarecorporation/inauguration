import hashlib
import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import bench_polyglot_compilers as bench


class CompilerBenchmarkTest(unittest.TestCase):
    def test_failed_commands_retain_timings_and_use_the_hashed_binary(self):
        with tempfile.TemporaryDirectory() as tmp:
            original = Path.cwd()
            os.chdir(tmp)
            try:
                root = Path.cwd()
                Path("docs/benchmarks").mkdir(parents=True)
                Path("other").mkdir()
                for name, label in [("in", "configured"), ("other/in", "decoy")]:
                    tool = Path(name)
                    tool.write_text(
                        f'#!/bin/sh\nif [ "$1" = --version ]; then echo {label}; exit 0; fi\n'
                        f"echo {label} >&2; exit 7\n"
                    )
                    tool.chmod(0o755)
                env = dict(
                    IN_BIN=str(root / "in"),
                    IN_COMMIT="fixture",
                    BENCH_RUNS="7",
                    BENCH_WARMUP_RUNS="1",
                    PATH=f"{root}/other:{os.environ['PATH']}",
                )
                with patch.dict(os.environ, env), patch("sys.argv", ["bench"]), patch.object(
                    bench, "CASES", [("C", "c", "object", "false")]
                ):
                    self.assertEqual(bench.main(), 1)
                report = Path("docs/benchmarks/polyglot-compilers.json").read_text()
                data = json.loads(report)
                row = data["rows"][0]
                self.assertEqual(row["status"], "compile failed")
                self.assertNotIn("speed_ratio_in_over_native", row)
                for side in ("native", "in"):
                    with self.subTest(side=side):
                        self.assertEqual(len(row[side + "_samples_ms"]), 7)
                        self.assertGreater(row[side + "_ms"], 0)
                self.assertEqual(
                    data["env"]["sha256"], hashlib.sha256(Path("in").read_bytes()).hexdigest()
                )
                self.assertEqual(data["env"]["version"], "configured")
                self.assertIn("configured", row["in_error"])
                self.assertNotIn(str(root), report)
            finally:
                os.chdir(original)


if __name__ == "__main__":
    unittest.main()
