"""Verify combined reports with small, synthetic benchmark logs."""
import io
import json
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path

if __package__:
    from . import native_report as report
else:
    import native_report as report


def fixture(directory, names):
    host = dict(arch="aarch64", kernel="test", cpus=4, python="3.11")
    common = dict(complete=True, host=host, utc="2026-01-01T00:00:00Z")
    layer = "sha256:" + "a" * 64
    engines = {e: dict(diff_ids=[layer], version="<test>", image_id=e) for e in names}
    matrix = dict(common, selected=names, engines=engines, levels=[1, 2], runs=2, repeats=1,
                  api=report.API, network="none", image=report.IMAGE, workloads=report.WORKLOADS,
                  warmups_per_worker=0, blocks=[], results=[])
    cli = dict(common, engines={e: {"image": layer} for e in names}, commands=report.WORKLOADS,
               options=dict(parallel=1, runs=2, warmups=0), batches=[], results={e: {} for e in names},
               argv_after_prefix=["run", "--rm", "--network", "none", report.IMAGE])
    for work, cmd in report.WORKLOADS.items():
        job = dict(Image=report.IMAGE, Cmd=cmd, HostConfig={"NetworkMode": "none"})
        api = dict(common, names=names, job=job, api=report.API, workload=work, runs=2,
                   warmups=0, iterations=[], engines={})
        for index, name in enumerate(names):
            def measured(ms):
                return dict(status="ok", raw_ms=[ms, ms], median_ms=ms, p95_ms=ms)
            # Deliberately give each metric a different winner.
            api["engines"][name] = dict(engines[name], **measured(index + 1))
            api["iterations"] += [dict(engine=name, elapsed_ms=index + 1)] * 2
            cli["results"][name][work] = measured(4 - index)
            cli["batches"].append(dict(engine=name, workload=work, latencies_ns=[(4 - index) * 10**6] * 2))
            for level in [1, 2]:
                key = dict(engine=name, workload=work, level=level)
                ns = (3 - level + abs(1 - index)) * 10**6
                block = dict(key, repeat=0, raw_ms=[1, 1], elapsed_ns=ns)
                matrix["blocks"].append(block)
                matrix["results"].append(dict(key, **report.summary([block])))
        filename = "api.json" if work == "true" else "api-shell.json"
        (directory / filename).write_text(json.dumps(api))
    (directory / "cli.json").write_text(json.dumps(cli))
    (directory / "throughput.json").write_text(json.dumps(matrix))
    (directory / "bolt.sha256").write_text("b" * 64 + "  /private/build/bolt\n")


class TestNativeReport(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.path = Path(tmp.name)
        fixture(self.path, ["bolt", "docker", "kiri"])

    def test_uses_actual_winners_and_escapes_labels(self):
        with redirect_stdout(io.StringIO()):
            report.main([str(self.path), "--environment", "Guest <script> & friends"])
        html = (self.path / "Bolt-benchmarks.html").read_text()
        self.assertIn("Guest &lt;script&gt; &amp; friends", html)
        self.assertIn("Bolt &lt;test&gt;", html)
        self.assertNotIn("/private/build", html)
        self.assertNotIn("<script", html)
        self.assertIn("1.000 <small>ms</small></dd><dd>Bolt", html)
        self.assertIn("2.000 <small>ms</small></dd><dd>Kiri Lite", html)
        self.assertIn("2,000.0 <small>jobs/s</small></dd><dd>Docker · 2 clients", html)
        self.assertEqual(html.count("<details>"), 6)

    def test_bolt_only(self):
        fixture(self.path, ["bolt"])
        html = report.render(self.path, "Linux")
        self.assertIn("Only Bolt ran in this trial", html)
        self.assertNotIn("First places by metric", html)
        self.assertNotIn("Kiri Lite", html)
        self.assertNotIn("<strong>", html)

    def test_matched_counts_include_ties_and_separate_throughput(self):
        matrix, serial, rates, _, _ = report.load(self.path)
        html = report.matched_results(serial, rates, matrix["engines"])
        # All four concurrent latency rows are tied. Bolt wins both API
        # medians, Kiri wins both CLI medians and Docker wins every rate.
        self.assertEqual(html.count("<strong>6 / 8</strong>"), 6)
        self.assertEqual(html.count("<td>4 / 8</td>"), 3)
        self.assertEqual(html.count("<td>0 / 4</td>"), 2)
        self.assertIn('<th class="name" scope="row">Docker</th>' + '<td>4 / 8</td>' * 3 +
                      '<td><strong>4 / 4</strong></td>', html)

    def test_tail_winner_uses_unrounded_values(self):
        matrix, serial, rates, _, _ = report.load(self.path)
        for row in rates["true"]:
            if row["engine"] == "docker" and row["level"] == 2:
                row["p99_ms"] -= .00001
        html = report.matched_results(serial, rates, matrix["engines"])
        self.assertEqual(html.count("<strong>6 / 8</strong>"), 4)
        self.assertEqual(html.count("<strong>5 / 8</strong>"), 2)

    def test_pooling_counts_samples_and_wall_time_without_averaging_percentiles(self):
        first, second = report.load(self.path), report.load(self.path)
        first[0]["nonce"], second[0]["nonce"] = "a", "b"
        second[0]["engines"]["bolt"]["socket"] = "/tmp/new.sock"
        second[1]["API"]["true"][0]["raw_ms"] = [2, 30]
        second[2]["true"][0]["blocks"][0].update(raw_ms=[1, 17], elapsed_ns=9000000)
        info, serial, rates, _, _ = report.combine([first, second])
        self.assertEqual(info["host"], first[0]["host"])
        self.assertEqual(serial["API"]["true"][0]["median_ms"], 1.5)
        self.assertEqual(serial["API"]["true"][0]["p99_ms"], 30)
        self.assertEqual(rates["true"][0]["p99_ms"], 17)
        self.assertAlmostEqual(rates["true"][0]["jobs_per_sec"], 4 * 1e9 / (3000000 + 9000000))
        self.assertEqual([b["repeat"] for b in rates["true"][0]["blocks"]], [0, 1])
        self.assertEqual(second[2]["true"][0]["blocks"][0]["repeat"], 0)

    def test_combining_preserves_individual_reports_and_rejects_incompatible_runs(self):
        other = self.path / "second"
        other.mkdir()
        fixture(other, ["bolt", "docker", "kiri"])
        for i, folder in enumerate((self.path, other)):
            path = folder / "throughput.json"
            path.write_text(json.dumps(dict(json.loads(path.read_text()), nonce=str(i))))
        output = self.path / "combined.html"
        with redirect_stdout(io.StringIO()):
            report.main([str(self.path), "--combine", str(other), "--output", str(output)])
        html = output.read_text()
        self.assertIn("Combined 2 trials", html)
        self.assertIn("Bolt in each trial", html)
        self.assertEqual(html.count("<td>2 / 8</td>"), 6)
        self.assertFalse((other / "Bolt-benchmarks.html").exists())
        trial = report.load(self.path)
        with self.assertRaisesRegex(ValueError, "nonce"):
            report.combine([trial, trial])
        for change in (lambda d: d["host"].update(kernel="other"),
                       lambda d: d.update(runs=42),
                       lambda d: d["engines"]["kiri"].update(version="other")):
            second = report.load(other)
            change(second[0])
            with self.assertRaises(ValueError):
                report.combine([trial, second])
        (other / "bolt.sha256").write_text("a" * 64)
        with self.assertRaisesRegex(ValueError, "binary"):
            report.render(self.path, "test", [other])

    def test_omission_table_and_client_labels(self):
        paths = []
        for i in range(3):
            directory = self.path / str(i)
            directory.mkdir()
            fixture(directory, ["bolt", "kiri"])
            path = directory / "throughput.json"
            path.write_text(json.dumps(dict(json.loads(path.read_text()), nonce=str(i))))
            path = directory / "cli.json"
            data = json.loads(path.read_text())
            data["engines"]["kiri"]["client"] = "Docker <test>"
            path.write_text(json.dumps(data))
            paths.append(directory)
        self.assertNotIn("Trial left out", report.render(paths[0], "test", paths[1:2]))
        html = report.render(paths[0], "test", paths[1:])
        self.assertIn("Kiri Lite · Docker &lt;test&gt;", html)
        self.assertIn("Trial left out", html)
        self.assertIn("vs Kiri Lite", html)
        self.assertNotIn("vs Docker", html)
        # Bolt wins three latencies for each of two serial API rows. CLI
        # and rates trail and matrix latency ties are excluded.
        self.assertEqual(html.count("<td>6 / 28</td>"), 3)

    def test_same_kernel_different_tunnel_settings_stay_separate(self):
        def trial(n):
            for name in ("api.json", "api-shell.json", "cli.json", "throughput.json"):
                path = self.path / name
                data = json.loads(path.read_text())
                data["nonce"] = str(n)
                data["host"]["fb_tunnels_only_for_init_net"] = n
                path.write_text(json.dumps(data))
            return report.load(self.path)

        stock = trial(0)
        offline = trial(1)
        self.assertIn("initial network namespace only (1)", report.render(self.path, "guest"))
        with self.assertRaisesRegex(ValueError, "different host"):
            report.combine([stock, offline])
        path = self.path / "api.json"
        changed = json.loads(path.read_text())
        changed["host"]["fb_tunnels_only_for_init_net"] = 0
        path.write_text(json.dumps(changed))
        with self.assertRaisesRegex(ValueError, "host mismatch"):
            report.load(self.path)

    def test_rejects_mismatches_and_incomplete_samples(self):
        for filename, corrupt in [
                ("api.json", lambda log: log.update(complete=False)),
                ("api-shell.json", lambda log: log["host"].update(cpus=8)),
                ("cli.json", lambda log: log["engines"]["bolt"].update(image="unrelated")),
                ("cli.json", lambda log: log["batches"].pop()),
                ("cli.json", lambda log: log["batches"].append(dict(engine="extra", workload="true"))),
                ("api.json", lambda log: log["iterations"].append(dict(engine="extra", elapsed_ms=1))),
                ("throughput.json", lambda log: log["results"][0].update(jobs_per_sec=100000)),
                ("throughput.json", lambda log: log["blocks"].pop())]:
            path = self.path / filename
            original = path.read_text()
            data = json.loads(original)
            corrupt(data)
            path.write_text(json.dumps(data))
            with self.subTest(filename=filename), self.assertRaises(ValueError):
                report.render(self.path, "Linux")
            path.write_text(original)


if __name__ == "__main__":
    unittest.main()
