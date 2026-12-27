"""Offline checks of the timing probe builder and the operator's summary."""

from contextlib import redirect_stdout
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

if __package__:
    from . import build_socket_timing as builder
else:
    import build_socket_timing as builder


SCRIPT = Path(__file__).with_name("summarize_capture_timing.py")


class TimingBuildTest(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.target = self.root / "target" / "socket-timing"
        stale = self.target / "release" / "telegram-api"
        stale.parent.mkdir(parents=True)
        stale.touch()

    def run_build(self, executable):
        records = [
            dict(reason="compiler-artifact", target=dict(name="other", kind=["bin"]),
                 executable=str(self.target / "release" / "other")),
            dict(reason="compiler-artifact", target=dict(name="telegram-api", kind=["bin"]),
                 executable=executable),
            dict(reason="build-finished", success=True),
        ]

        def cargo(args, **kwargs):
            output = ""
            if args[1] == "build" and any(arg.startswith("--message-format=json") for arg in args):
                output = "\n".join(map(json.dumps, records))
            return subprocess.CompletedProcess(args, 0, stdout=output)

        with (patch.object(builder, "ROOT", self.root),
              patch.object(builder, "prepare", return_value=self.root),
              patch.object(subprocess, "run", side_effect=cargo),
              patch.object(sys, "argv", ["build_socket_timing.py", str(self.root), "--release"]),
              redirect_stdout(io.StringIO()) as output):
            builder.main()
        return output.getvalue().strip()

    def test_read_timestamp_overlay_applies_to_the_distributed_sender(self):
        subprocess.run(
            ["git", "apply", "--check", "--whitespace=error", "--directory=vendor",
             builder.PROBES / "grammers-socket-timing.patch"],
            cwd=builder.ROOT, check=True,
        )

    def test_reports_cargo_executable_under_explicit_target(self):
        built = self.target / "aarch64-apple-darwin" / "release" / "telegram-api"
        built.parent.mkdir(parents=True)
        built.touch()
        self.assertEqual(self.run_build(str(built)), str(built))

    def test_missing_artifact_never_falls_back_to_stale_binary(self):
        for missing in [None, str(self.target / "missing" / "telegram-api")]:
            with self.subTest(missing=missing), self.assertRaises(SystemExit):
                self.run_build(missing)


class TimingSummaryTest(unittest.TestCase):
    def run_records(self, records):
        return subprocess.run(
            [sys.executable, SCRIPT],
            input="\n".join(json.dumps(r) for r in records) + "\n",
            capture_output=True, text=True, check=False,
        )

    def test_separate_live_paths_replayed_pages_and_missing_socket_times(self):
        base = dict(event="group_capture_timing", stream="1234deadbeef1234", seq=1,
                    dropped_before=0, recovering=False, source="live", observed_at="fixture_time",
                    posted_to_socket_ms=3000, posted_to_dequeue_ms=3010,
                    socket_to_dequeue_us=10000, dequeue_to_append_us=50000,
                    append_to_insert_us=1000, insert_to_commit_us=2500)
        ordinary = dict(base, seq=2, posted_to_socket_ms=None, socket_to_dequeue_us=None)
        delayed = dict(base, seq=3, posted_to_socket_ms=5000, posted_to_dequeue_ms=5010,
                       dropped_before=7)
        catchup = dict(ordinary, seq=4, source="channel_difference", recovering=True,
                       posted_to_dequeue_ms=None, dequeue_to_append_us=None)
        result = self.run_records([base, ordinary, {"MESSAGE": json.dumps(delayed)}, catchup,
                                   dict(base, seq=5, posted_to_socket_ms=-300, posted_to_dequeue_ms=-290),
                                   {"unrelated": "sensitive fixture"}])
        self.assertEqual(result.returncode, 0, result.stderr)
        summary = json.loads(result.stdout)
        self.assertEqual(summary["live"], 4)
        self.assertEqual(summary["socket_samples"], 3)
        self.assertEqual(summary["sources"]["channel_difference"], 1)
        self.assertEqual(summary["reported_drops"], 7)
        self.assertEqual(summary["negative_post_age"], 1)
        stages = summary["live_ms"]
        self.assertEqual(stages["post_to_socket"]["median"], 3000)
        self.assertEqual(stages["post_to_socket"]["p95"], 5000)
        self.assertEqual(stages["socket_to_dequeue"]["median"], 10)
        self.assertEqual(stages["dequeue_to_append"]["n"], 4)
        self.assertEqual(stages["insert_to_commit"]["median"], 2.5)
        for private in ["1234deadbeef1234", "fixture_time", "sensitive fixture"]:
            self.assertNotIn(private, result.stdout + result.stderr)

    def test_rejects_bad_measurements_without_echoing_input(self):
        for records in [[], [{"event": "group_capture_timing", "source": "private-value"}]]:
            with self.subTest(records=records):
                result = self.run_records(records)
                self.assertNotEqual(result.returncode, 0)
                self.assertNotIn("private-value", result.stdout + result.stderr)
