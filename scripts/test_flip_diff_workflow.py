#!/usr/bin/env python3
"""Behavioural tests for .github/workflows/flip-diff.yml's guards.

Run with: python3 -m pytest scripts/test_flip_diff_workflow.py
(or directly: python3 scripts/test_flip_diff_workflow.py)

The flip-diff job is a required status check that, by design,
succeeds without measuring when a pull request never asks for a
measurement. PR #1169 showed the hollow version of that pass: its
body carried a `## Flip-diff keywords` heading and a `flip-diff:`
line, neither of which the keyword resolver recognises, so zero
keywords resolved and the check succeeded in seconds without
measuring the change it was written for. The guards pinned here
make that shape fail loudly:

- intent (the body mentions flip-diff anywhere, or a label begins
  with flip-diff) with zero resolved keywords fails the resolve
  step instead of skipping;
- keywords that resolve but select zero records fail the
  population step instead of reporting gain 0 / loss 0.

The tests execute the workflow's own step scripts, extracted from
the YAML and rendered with the pull_request event, so they test
the bash that actually runs — not a copy of it. The designed
silent skip (no mention, no label) is pinned as a control.
"""

import importlib.util
import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

WORKFLOW = (Path(__file__).parent.parent / ".github" / "workflows"
            / "flip-diff.yml")
SCRIPT = Path(__file__).parent / "ci-subset-tools.py"

_spec = importlib.util.spec_from_file_location(
    "ci_subset_tools", SCRIPT)
tools = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(tools)

RESOLVE_STEP = "Resolve target (keywords, head, base, PR)"
POPULATION_STEP = "Build topical population"
GUARD_STEP = "Guard against an empty population"


def workflow_text():
    return WORKFLOW.read_text()


def step_script(text, step_name):
    """The `run: |` block of the named step, dedented.

    Steps sit at six-space indent, their `run: |` key at eight,
    and the script body at ten; the block ends at the first
    non-blank line indented less than the body.
    """
    lines = text.splitlines()
    start = lines.index(f"      - name: {step_name}")
    run = next(i for i in range(start, len(lines))
               if lines[i] == "        run: |")
    body = []
    for line in lines[run + 1:]:
        if line.strip() == "":
            body.append("")
        elif line.startswith("          "):
            body.append(line[10:])
        else:
            break
    return "\n".join(body) + "\n"


def render(script, values):
    """Substitute ${{ }} expressions from `values` by inner name.

    Every expression in the script must be named in `values`: a
    new expression appearing in the workflow fails the test here
    rather than rendering to a placeholder silently.
    """
    def repl(m):
        key = m.group(1).strip()
        if key not in values:
            raise AssertionError(f"unrendered expression: {key}")
        return values[key]
    return re.sub(r"\$\{\{([^}]*)\}\}", repl, script)


def run_bash(script, env):
    with tempfile.NamedTemporaryFile(
            "w", suffix=".sh", delete=False) as f:
        f.write(script)
        path = f.name
    try:
        proc = subprocess.run(
            ["bash", path], env=env, capture_output=True, text=True,
            timeout=60)
        return proc.returncode, proc.stdout + proc.stderr
    finally:
        os.unlink(path)


def resolve(body, labels):
    """Run the resolve step as a pull_request event would.

    Returns (exit code, output text, outputs dict).
    """
    script = render(step_script(workflow_text(), RESOLVE_STEP), {
        "github.event_name": "pull_request",
        "github.sha": "0" * 40,
    })
    with tempfile.TemporaryDirectory() as td:
        outputs = Path(td) / "outputs"
        outputs.touch()
        env = {
            "PATH": os.environ["PATH"],
            "LABELS_JSON": json.dumps(labels),
            "PR_BODY": body,
            "PR_NUMBER": "1169",
            "PR_HEAD_SHA": "1" * 40,
            "PR_BASE_SHA": "2" * 40,
            "INPUT_KEYWORDS": "",
            "INPUT_PR": "",
            "INPUT_HEAD": "",
            "INPUT_BASE": "",
            "GITHUB_OUTPUT": str(outputs),
        }
        rc, out = run_bash(script, env)
        parsed = {}
        for line in outputs.read_text().splitlines():
            if "=" in line:
                k, v = line.split("=", 1)
                parsed[k] = v
        return rc, out, parsed


def population_guard(keywords, population):
    """Run the empty-population guard step over a fixture.

    Returns (exit code, output text).
    """
    script = render(step_script(workflow_text(), GUARD_STEP), {
        "steps.cfg.outputs.keywords": keywords,
    })
    with tempfile.TemporaryDirectory() as td:
        (Path(td) / "population.json").write_text(
            json.dumps(population))
        env = {"PATH": os.environ["PATH"], "RUNNER_TEMP": td}
        return run_bash(script, env)


class ResolveGuardTest(unittest.TestCase):
    def test_1169_shaped_body_trips_the_guard(self):
        # PR #1169's actual shape: a heading and a `flip-diff:`
        # line, neither recognised by the resolver.
        body = ("## Flip-diff keywords\n\n"
                "flip-diff: aggregate moves, unions, coroutine, "
                "async, past-end writes, dead-frame pointers, "
                "deep recursion, stack overflow\n")
        rc, out, _ = resolve(body, [])
        self.assertNotEqual(rc, 0, out)
        self.assertIn("::error::", out)
        # The error names both canonical forms.
        self.assertIn("flip-diff keywords: kw1, kw2", out)
        self.assertIn("flip-diff:kw1+kw2", out)

    def test_canonical_line_with_empty_tail_trips_the_guard(self):
        rc, out, _ = resolve("flip-diff keywords:\n", [])
        self.assertNotEqual(rc, 0, out)
        self.assertIn("::error::", out)

    def test_unparsable_label_trips_the_guard(self):
        rc, out, _ = resolve("", ["flip-diff:"])
        self.assertNotEqual(rc, 0, out)
        self.assertIn("::error::", out)
        rc, out, _ = resolve("", ["flip-diff:+"])
        self.assertNotEqual(rc, 0, out)
        self.assertIn("::error::", out)

    def test_canonical_body_line_resolves(self):
        rc, out, outputs = resolve(
            "A change.\n\nflip-diff keywords: aggregate moves, "
            "unions\n", [])
        self.assertEqual(rc, 0, out)
        self.assertEqual(outputs.get("skip"), "0")
        # The body path strips whitespace from the keyword tail.
        self.assertIn("aggregatemoves", outputs.get("keywords", ""))
        self.assertIn("unions", outputs.get("keywords", ""))

    def test_label_resolves(self):
        rc, out, outputs = resolve(
            "", ["flip-diff:aggregate moves+unions"])
        self.assertEqual(rc, 0, out)
        self.assertEqual(outputs.get("skip"), "0")
        self.assertEqual(outputs.get("keywords"),
                         "aggregate moves,unions")

    def test_no_mention_skips_silently(self):
        # The designed pass: no flip-diff mention, no label.
        rc, out, outputs = resolve("Fix a typo in the docs.", [])
        self.assertEqual(rc, 0, out)
        self.assertEqual(outputs.get("skip"), "1")
        self.assertNotIn("::error::", out)


class PopulationGuardTest(unittest.TestCase):
    def test_empty_population_trips_the_guard(self):
        rc, out = population_guard("zzznomatch", {"tests": []})
        self.assertNotEqual(rc, 0, out)
        self.assertIn("::error::", out)
        self.assertIn("0 records", out)

    def test_nonempty_population_passes(self):
        rc, out = population_guard(
            "mir", {"tests": [{"path": "tests/ui/mir/x.rs",
                               "nature": "exec"}]})
        self.assertEqual(rc, 0, out)
        self.assertIn("population: 1 records", out)

    def test_filter_chain_into_the_guard(self):
        # End to end: the real filter subcommand selects the
        # population, and the guard judges what it produced.
        survey = {"tests": [{"path": "tests/ui/mir/x.rs",
                             "nature": "exec"}],
                  "aggregates": {}}
        with tempfile.TemporaryDirectory() as td:
            survey_path = Path(td) / "survey.json"
            survey_path.write_text(json.dumps(survey))
            for keywords, kept in (("zzznomatch", 0), ("mir", 1)):
                out_path = Path(td) / "population.json"
                proc = subprocess.run(
                    [sys.executable, str(SCRIPT), "filter",
                     "--survey", str(survey_path),
                     "--keywords", keywords,
                     "--out", str(out_path)],
                    capture_output=True, text=True, timeout=60)
                self.assertEqual(proc.returncode, 0, proc.stderr)
                population = json.loads(out_path.read_text())
                self.assertEqual(len(population["tests"]), kept)
                rc, out = population_guard(
                    keywords, population)
                if kept == 0:
                    self.assertNotEqual(rc, 0, out)
                else:
                    self.assertEqual(rc, 0, out)


class GuardStructureTest(unittest.TestCase):
    def test_population_guard_sits_between_filter_and_builds(self):
        text = workflow_text()
        order = [text.index(f"- name: {name}") for name in
                 (POPULATION_STEP, GUARD_STEP, "Build head driver")]
        self.assertEqual(order, sorted(order))

    def test_population_guard_runs_only_when_not_skipped(self):
        text = workflow_text()
        start = text.index(f"- name: {GUARD_STEP}")
        block = text[start:start + 800]
        self.assertIn("if: steps.cfg.outputs.skip != '1'", block)


if __name__ == "__main__":
    unittest.main()
