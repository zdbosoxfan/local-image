"""scripts/auto-port-run.sh against a temporary origin, with cargo and gh replaced by stand-ins."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[2] / "scripts/auto-port-run.sh"
# `cargo xtask auto-port --report DIR` points auto-port/photocraft at a new commit on origin/main
# (FAKE_PORT names it; empty leaves the branch at origin/main), writes DIR/photocraft.txt and exits
# with FAKE_EXIT. `gh pr list` prints FAKE_PR. Every call is logged to CALL_LOG.
STAND_IN = r'''#!/usr/bin/env python3
import json, os, pathlib, subprocess, sys
name, args = pathlib.Path(sys.argv[0]).name, sys.argv[1:]
with open(os.environ["CALL_LOG"], "a") as f:
    f.write(json.dumps([name, args]) + "\n")
if name == "cargo" and args[:2] == ["xtask", "auto-port"]:
    git = lambda *a: subprocess.run(["git", *a], check=True, capture_output=True, text=True).stdout.strip()
    tip = git("rev-parse", "origin/main")
    if os.environ["FAKE_PORT"]:
        tip = git("commit-tree", "origin/main^{tree}", "-p", "origin/main", "-m", os.environ["FAKE_PORT"])
    git("update-ref", "refs/heads/auto-port/photocraft", tip)
    report = pathlib.Path(args[args.index("--report") + 1])
    report.mkdir(parents=True, exist_ok=True)
    (report / "photocraft.txt").write_text("Upstream auto-port 2026-12-01  PhotoCraft\nUpdated (1)\n")
    sys.exit(int(os.environ["FAKE_EXIT"]))
if name == "gh" and args[:2] == ["pr", "list"]:
    print(os.environ.get("FAKE_PR", ""))
if name == "gh" and args[:2] in (["pr", "create"], ["pr", "view"]):
    print("https://github.invalid/pull/7")
'''


def git(cwd, *args):
    return subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True, text=True).stdout.strip()


class AutoPortRunTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        tools = root / "bin"
        tools.mkdir()
        for name in ["cargo", "gh"]:
            (tools / name).write_text(STAND_IN)
            (tools / name).chmod(0o755)
        self.log = root / "calls.jsonl"
        self.env = {
            **os.environ,
            "PATH": f"{tools}{os.pathsep}{os.environ['PATH']}",
            "CALL_LOG": str(self.log),
            "AUTO_PORT_MIN_FREE_GB": "0",
            "GIT_AUTHOR_NAME": "Fixture", "GIT_AUTHOR_EMAIL": "fixture@example.invalid",
            "GIT_COMMITTER_NAME": "Fixture", "GIT_COMMITTER_EMAIL": "fixture@example.invalid",
            "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1",
        }
        self.env.pop("CARGO", None)
        self.origin = root / "origin.git"
        self.checkout = root / "checkout"
        subprocess.run(["git", "init", "--quiet", "--bare", "--initial-branch=main", str(self.origin)], check=True, env=self.env)
        subprocess.run(["git", "clone", "--quiet", str(self.origin), str(self.checkout)], check=True, env=self.env, capture_output=True)
        # The script moves the checkout to origin/main and runs the copy found there.
        self.script = self.checkout / "scripts/auto-port-run.sh"
        self.script.parent.mkdir()
        self.script.write_text(SCRIPT.read_text())
        self.git("add", "scripts")
        self.git("commit", "--quiet", "-m", "Start")
        self.git("push", "--quiet", "origin", "HEAD:main")

    def git(self, *args):
        return subprocess.run(["git", *args], cwd=self.checkout, check=True, capture_output=True, text=True, env=self.env).stdout.strip()

    def run_script(self, exit_code, port="Port photocraft 0123456789ab: Fix blur", pr="", flags=()):
        self.log.unlink(missing_ok=True)
        env = {**self.env, "FAKE_EXIT": str(exit_code), "FAKE_PORT": port, "FAKE_PR": pr}
        result = subprocess.run(["bash", str(self.script), str(self.checkout), *flags], env=env, capture_output=True, text=True)
        calls = [json.loads(line) for line in self.log.read_text().splitlines()] if self.log.exists() else []
        return result, calls

    def origin_branch(self):
        return git(self.origin, "for-each-ref", "--format=%(objectname)", "refs/heads/auto-port/photocraft")

    def test_the_checkout_moves_to_origin_main_and_runs_the_script_found_there(self):
        updated = SCRIPT.read_text().replace("set -euo pipefail\n", "set -euo pipefail\necho 'script from main' >&2\n", 1)
        self.script.write_text(updated)
        self.git("commit", "--quiet", "--all", "-m", "Update the script")
        self.git("push", "--quiet", "origin", "HEAD:main")
        self.git("reset", "--quiet", "--hard", "HEAD~1")
        result, _ = self.run_script(0)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stderr.count("script from main"), 1, result.stderr)
        self.assertEqual(self.git("rev-parse", "HEAD"), git(self.origin, "rev-parse", "main"))

    def test_the_locked_dependencies_are_fetched_before_any_xtask_command(self):
        _, calls = self.run_script(0)
        cargo = [c[1] for c in calls if c[0] == "cargo"]
        self.assertEqual(cargo[0], ["fetch", "--locked"], cargo)
        self.assertEqual(cargo[1], ["xtask", "upstream-fetch"], cargo)

    def test_it_refuses_to_run_without_a_checkout(self):
        result = subprocess.run(["bash", str(self.script)], env=self.env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertIn("usage:", result.stderr)
        self.assertFalse(self.log.exists())

    def test_a_failed_auto_port_pushes_nothing(self):
        result, calls = self.run_script(1)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("nothing pushed", result.stderr)
        self.assertEqual(self.origin_branch(), "")
        self.assertFalse([c for c in calls if c[0] == "gh"], calls)

    def test_ports_that_need_help_are_pushed_with_a_draft_pull_request(self):
        result, calls = self.run_script(4)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.origin_branch(), self.git("rev-parse", "auto-port/photocraft"))
        gh = [c[1] for c in calls if c[0] == "gh"]
        self.assertEqual(gh[1][:6], ["pr", "create", "--draft", "--base", "main", "--head"], gh)
        self.assertEqual(len(gh), 2, gh)
        body = (self.checkout / "target/upstream/auto-port-reports/photocraft.md").read_text()
        self.assertIn("```text\nUpstream auto-port 2026-12-01  PhotoCraft\nUpdated (1)\n```", body)

    def test_local_tags_stay_local_even_when_git_is_set_to_follow_them(self):
        self.git("config", "push.followTags", "true")
        self.git("tag", "--annotate", "--message", "Local only", "v0-local", "origin/main")
        result, _ = self.run_script(0)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotEqual(self.origin_branch(), "")
        self.assertEqual(git(self.origin, "tag"), "")

    def test_a_branch_auto_port_rewrote_replaces_its_last_push_and_updates_the_open_pull_request(self):
        self.run_script(0)
        result, calls = self.run_script(0, port="Port photocraft 0123456789ab: Fix blur, again", pr="7")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.origin_branch(), self.git("rev-parse", "auto-port/photocraft"))
        gh = [c[1] for c in calls if c[0] == "gh"]
        self.assertEqual(gh[1][:3], ["pr", "edit", "7"], gh)

    def test_commits_someone_else_pushed_are_left_alone(self):
        self.run_script(0)
        theirs = self.git("commit-tree", "auto-port/photocraft^{tree}", "-p", "auto-port/photocraft", "-m", "Review fix")
        self.git("push", "--quiet", "origin", f"{theirs}:refs/heads/auto-port/photocraft")
        result, calls = self.run_script(0, port="Port photocraft 0123456789ab: Fix blur, again")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("did not push; left as it is", result.stderr)
        self.assertEqual(self.origin_branch(), theirs)
        self.assertFalse([c for c in calls if c[0] == "gh"], calls)

    def test_a_branch_with_nothing_past_main_is_not_pushed(self):
        result, calls = self.run_script(0, port="")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.origin_branch(), "")
        self.assertFalse([c for c in calls if c[0] == "gh"], calls)

    def test_no_push_stops_after_auto_port_with_its_status(self):
        result, calls = self.run_script(4, flags=["--no-push", "--limit", "5"])
        self.assertEqual(result.returncode, 4, result.stderr)
        self.assertEqual(self.origin_branch(), "")
        self.assertFalse([c for c in calls if c[0] == "gh"], calls)
        auto_port = [c[1] for c in calls if c[0] == "cargo" and c[1][:2] == ["xtask", "auto-port"]]
        self.assertEqual(auto_port, [["xtask", "auto-port", "--report", "target/upstream/auto-port-reports", "--limit", "5"]])

    def test_the_pull_request_url_is_written_beside_the_report(self):
        for pr in ["", "7"]:
            result, _ = self.run_script(0, port=f"Port photocraft 0123456789ab: Fix blur {pr}", pr=pr)
            self.assertEqual(result.returncode, 0, result.stderr)
            url = (self.checkout / "target/upstream/auto-port-reports/photocraft.pr").read_text()
            self.assertEqual(url, "https://github.invalid/pull/7\n")

    def test_a_bad_flag_is_refused_before_anything_runs(self):
        for flags in (["--limit"], ["--limit", "x"], ["--push"]):
            result, calls = self.run_script(0, flags=flags)
            self.assertEqual(result.returncode, 2, result.stderr)
            self.assertIn("usage:", result.stderr)
            self.assertEqual(calls, [])

    def test_what_a_stopped_run_left_on_its_branch_is_dropped_first(self):
        notes = self.checkout / "notes.txt"
        notes.write_text("ours\n")
        self.git("add", "notes.txt")
        self.git("commit", "--quiet", "-m", "Notes")
        self.git("push", "--quiet", "origin", "HEAD:main")
        self.git("checkout", "--quiet", "-B", "auto-port/photocraft")
        notes.write_text("half applied\n")
        (self.checkout / "stray.txt").write_text("left\n")
        result, _ = self.run_script(0, flags=["--no-push"])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(notes.read_text(), "ours\n")
        self.assertFalse((self.checkout / "stray.txt").exists())


if __name__ == "__main__":
    unittest.main()
