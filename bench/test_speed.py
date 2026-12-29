# SPDX-License-Identifier: BSD-2-Clause
"""Run from the repo root with python3 bench/test_speed.py."""
import unittest

from speed import android_suite, pool, summarize


def sample(name, ref, rust):
    def runs(times):
        return [{"frames": 3, "frame_delay": 1, "wall_ns": t * 1_000_000,
                 "cpu_steal_ns": 1_000_000, "peak_kib": 100} for t in times]

    return {"file": name, "frames": 3, "yuv_sha256": "a" * 64,
            "runs": {"ref": runs(ref), "rust": runs(rust)}}


def report(*samples):
    return {"settings": {k: {"threads": 1, "max_frame_delay": 1} for k in ("ref", "rust")},
            "samples": samples}


class SpeedTest(unittest.TestCase):
    def test_android_combines_distinct_inputs_only_on_matching_builds(self):
        def trial(name, ref, rust):
            data = sample(name, ref, rust)
            data["runs"]["aosp"] = data["runs"].pop("ref")
            files = ["decode-aosp", "decode-ivf", "libdav1d.so", "librav1d.so"]
            return dict(data, input_sha256=name * 64, device="test", cpu=2,
                        binary_sha256={f: "a" * 64 for f in files},
                        threads=1, max_frame_delay=1)

        first, second = trial("a", [10, 10], [8, 8]), trial("b", [20, 20], [13, 13])
        result = summarize(android_suite([first, second]), "ref", "rust", 500)
        self.assertAlmostEqual(result["reduction_pct"], 30)
        self.assertTrue(result["faster_on_suite"])
        for bad in [first, dict(second, cpu=1), dict(second, device="other"),
                    dict(second, binary_sha256={}), dict(second, threads=2)]:
            with self.assertRaises(ValueError):
                android_suite([first, bad])
        with self.assertRaises(ValueError):
            android_suite([dict(first, binary_sha256={})])

    def test_sum_of_medians_uses_elapsed_time(self):
        data = report(sample("a", [10, 10, 200], [11, 11, 220]),
                      sample("b", [90, 90, 90], [69, 69, 69]))
        result = summarize(data, "ref", "rust", 500)
        self.assertEqual((result["reference_ms"], result["candidate_ms"]), (100, 80))
        self.assertAlmostEqual(result["reduction_pct"], 20)
        self.assertEqual([item["wins"] for item in result["files"]], [0, 3])

    def test_paired_rounds(self):
        data = report(sample("a", [10, 100, 1000], [9, 90, 900]))
        result = summarize(data, "ref", "rust", 500)
        self.assertTrue(result["faster_on_suite"])
        for bound in result["bootstrap_95_pct"]:
            self.assertAlmostEqual(bound, 10)

    def test_uncertain_or_equal_does_not_pass(self):
        for times in ([10, 10, 10], [9, 9, 12]):
            data = report(sample("a", [10, 10, 10], times))
            self.assertFalse(summarize(data, "ref", "rust", 500)["faster_on_suite"])

    def test_pool_compares_binaries_and_combines_raw_rounds(self):
        def trial(times):
            item = sample("a", [10] * len(times), times)
            item["input_sha256"] = "b" * 64
            return dict(report(item), system="Linux", cpu_affinity=[1],
                        driver_sha256={"ref": "a" * 64, "rust": "b" * 64})

        first = trial([9, 9])
        second = trial([11, 11, 11])
        merged = pool([first, second], "ref", "rust")
        result = summarize(merged, "ref", "rust", 500)
        self.assertEqual(result["files"][0]["rounds"], 5)
        self.assertEqual(result["candidate_ms"], 11)
        self.assertEqual(result["files"][0]["wins"], 2)
        for item, key, bad in [
            (second, "cpu_affinity", [2]),
            (second["driver_sha256"], "rust", "c" * 64),
            (second["samples"][0], "input_sha256", "c" * 64),
            (second["samples"][0], "yuv_sha256", "c" * 64),
        ]:
            good, item[key] = item[key], bad
            with self.assertRaises(ValueError):
                pool([first, second], "ref", "rust")
            item[key] = good

    def test_rejects_incomplete_or_different_work(self):
        data = report(sample("a", [10, 10], [9, 9]))
        for item, key, bad in [
            (data["settings"]["rust"], "threads", 2),
            (data["samples"][0], "yuv_sha256", ""),
            (data["samples"][0]["runs"]["rust"][0], "frames", 2),
            (data["samples"][0]["runs"]["ref"][0], "frame_delay", 2),
        ]:
            good, item[key] = item[key], bad
            with self.assertRaises(ValueError):
                summarize(data, "ref", "rust", 500)
            item[key] = good
        data["samples"][0]["runs"]["ref"].pop()
        with self.assertRaises(ValueError):
            summarize(data, "ref", "rust", 500)


if __name__ == "__main__":
    unittest.main()
