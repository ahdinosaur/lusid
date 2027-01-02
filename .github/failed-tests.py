#!/usr/bin/env python3
"""Write the tests a nextest run failed as annotations of a GitHub job.

    python3 .github/failed-tests.py target/nextest/ci/junit.xml
    python3 -B -m doctest .github/failed-tests.py

A job's log is read only by someone signed in to GitHub. Its annotations
are read by anyone, from GitHub's API:

    https://api.github.com/repos/<owner>/<repo>/check-runs/<job id>/annotations

So a red run says here which tests failed and what they said, to a reader
who is not signed in. The argument is the JUnit report nextest writes
under the profile `ci` (`.config/nextest.toml`). The second line above
runs the examples in this file, as CI does.

Two kinds of annotation are written:

- **Errors** name every failed test, a line each, under the number of
  what it said: `[1] lusid::main root_apply::...`.
- **Notices** hold what the tests said as they failed, one for each thing
  said, titled by its number. Tests that said the same words share a
  number, and what the most tests said is `[1]`.

GitHub's runner keeps the first ten annotations of a kind from one step,
and the first 4096 characters of each (`_maxCountPerIssueType` and
`_maxIssueMessageLength` in `src/Runner.Worker/ExecutionContext.cs` of
actions/runner 2.339.1). So the names are split to fit, and each kind says
in its last annotation what it leaves out. Tests whose words differ, as
by a scratch path, take a notice each, and so may fill all ten.

A test is here only where nextest's run ended and wrote its report: a
failed build or doctest is in the log of `just test` alone, and so is a
test that hangs until the job is ended.
"""

import re
import sys
import xml.etree.ElementTree as ET

# The most characters of an annotation the runner keeps.
KEPT = 4096

# The most annotations of one kind the runner keeps from a step.
OF_A_KIND = 10

# What ends a notice whose words were cut to fit.
CUT = "\n(cut: the log of `just test` has the rest)"


def data(text):
    r"""`text` as the message of a workflow command: `escapeData` in
    `packages/core/src/command.ts` of actions/toolkit, `@actions/core`
    3.1.0.

    >>> data("50%\nof it")
    '50%25%0Aof it'
    """
    return text.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")


def property_of(text):
    """`text` as a property of a workflow command: `escapeProperty` in
    the same file.

    >>> property_of("lusid::main a, b")
    'lusid%3A%3Amain a%2C b'
    """
    return data(text).replace(":", "%3A").replace(",", "%2C")


def fitted(lines, room):
    r"""`lines`, a line each, in `room` characters at most: where they do
    not all fit, as many as do and a last line that counts the rest.

    >>> fitted(["a", "b"], 3)
    'a\nb'
    >>> fitted(["first", "second", "third"], 16)
    'first\nand 2 more'
    """
    whole = "\n".join(lines)
    if len(whole) <= room:
        return whole
    kept = []
    for at, line in enumerate(lines):
        after = f"and {len(lines) - at - 1} more"
        if len("\n".join(kept + [line, after])) > room:
            break
        kept.append(line)
    return "\n".join(kept + [f"and {len(lines) - len(kept)} more"])


def in_pieces(lines, room, most):
    r"""`lines`, a line each, in pieces of `room` characters at most, and
    `most` pieces at most: where they do not all fit, the last piece
    counts the rest.

    >>> in_pieces(["a", "b", "c"], 3, 10)
    ['a\nb', 'c']
    >>> in_pieces(["first", "second", "third", "fourth", "fifth"], 16, 2)
    ['first\nsecond', 'third\nand 2 more']
    """
    pieces = [[]]
    for line in lines:
        if pieces[-1] and len("\n".join(pieces[-1] + [line])) > room:
            pieces.append([])
        pieces[-1].append(line)
    if len(pieces) > most:
        rest = [line for piece in pieces[most - 1 :] for line in piece]
        return ["\n".join(piece) for piece in pieces[: most - 1]] + [fitted(rest, room)]
    return ["\n".join(piece) for piece in pieces]


def shared(said):
    r"""What a test said as it failed, without what is its own: the
    thread's name and the process's number that open a panic's first line.

    >>> shared("thread 'a::b' (4242) panicked at src/lib.rs:7:9:\nno")
    'panicked at src/lib.rs:7:9:\nno'
    >>> shared("process aborted with signal 6 (SIGABRT)")
    'process aborted with signal 6 (SIGABRT)'
    """
    return re.sub(r"\Athread '[^']*'(?: \(\d+\))? ", "", said)


def by_what_they_said(tests):
    """`tests`, each a name and what it said, as each thing said with the
    names of the tests that said it: what the most tests said first, and
    else in the report's order.

    >>> by_what_they_said([("a", "x"), ("b", "y"), ("c", "y")])
    [('y', ['b', 'c']), ('x', ['a'])]
    """
    names = {}
    for name, said in tests:
        names.setdefault(said, []).append(name)
    return sorted(names.items(), key=lambda group: -len(group[1]))


def annotations(tests):
    r"""The annotations for `tests`, each a kind, a title and a message
    that the runner keeps whole.

    >>> for kind, title, message in annotations([("a", "x"), ("b", "y"), ("c", "y")]):
    ...     print(kind, "|", title, "|", message.replace("\n", " / "))
    error | Failed tests: 3 | [1] b / [1] c / [2] a
    notice | [1] What 2 of the 3 failed tests said | y
    notice | [2] What 1 of the 3 failed tests said | x

    More things said than the runner keeps notices, and the last notice
    counts what is left out:

    >>> many = annotations([(f"test {at}", f"said {at}") for at in range(12)])
    >>> [kind for kind, _, _ in many].count("notice")
    10
    >>> many[-1]
    ('notice', 'Not shown', 'What the 3 failed tests under [10] to [12] said is in the log of `just test` alone.')

    More names than fit one error, and words longer than a notice keeps:

    >>> long = annotations([("n" * 120 + str(at), "s" * 5000) for at in range(100)])
    >>> [(kind, title, len(message) <= KEPT) for kind, title, message in long]
    ... # doctest: +NORMALIZE_WHITESPACE
    [('error', 'Failed tests: 100, part 1 of 4', True),
     ('error', 'Failed tests: 100, part 2 of 4', True),
     ('error', 'Failed tests: 100, part 3 of 4', True),
     ('error', 'Failed tests: 100, part 4 of 4', True),
     ('notice', '[1] What 100 of the 100 failed tests said', True)]
    >>> sum(message.count("[1] ") for kind, _, message in long if kind == "error")
    100
    >>> long[-1][2][-46:]
    'sss\n(cut: the log of `just test` has the rest)'
    """
    total = len(tests)
    groups = by_what_they_said(tests)
    lines = [f"[{at}] {name}" for at, (_, names) in enumerate(groups, start=1) for name in names]
    pieces = in_pieces(lines, KEPT, OF_A_KIND)
    written = []
    for at, piece in enumerate(pieces, start=1):
        part = f", part {at} of {len(pieces)}" if len(pieces) > 1 else ""
        written.append(("error", f"Failed tests: {total}{part}", piece))
    # Where not every thing said has a notice, the last notice says so.
    shown = len(groups) if len(groups) <= OF_A_KIND else OF_A_KIND - 1
    for at, (said, names) in enumerate(groups[:shown], start=1):
        if len(said) > KEPT:
            said = said[: KEPT - len(CUT)] + CUT
        title = f"[{at}] What {len(names)} of the {total} failed tests said"
        written.append(("notice", title, said))
    if shown < len(groups):
        left = sum(len(names) for _, names in groups[shown:])
        written.append(
            (
                "notice",
                "Not shown",
                f"What the {left} failed tests under [{shown + 1}] to [{len(groups)}] said is "
                "in the log of `just test` alone.",
            )
        )
    return written


def failed(report):
    """Each test the report at `report` marks with a `failure` or an
    `error`, as its name and what it said.

    >>> from io import StringIO
    >>> failed(StringIO('''<testsuites><testsuite name="a::main">
    ...   <testcase name="passes" classname="a::main"/>
    ...   <testcase name="panics" classname="a::main">
    ...     <failure message="m" type="t">thread 'panics' (7) panicked at a.rs:1:1:
    ... no &amp; no</failure>
    ...     <system-err>more</system-err>
    ...   </testcase>
    ...   <testcase name="never_starts" classname="a::main">
    ...     <error message="could not start" type="t"/>
    ...   </testcase>
    ... </testsuite></testsuites>'''))
    [('a::main panics', 'panicked at a.rs:1:1:\\nno & no'), ('a::main never_starts', 'could not start')]
    """
    tests = []
    for case in ET.parse(report).getroot().iter("testcase"):
        for kind in ("failure", "error"):
            end = case.find(kind)
            if end is not None:
                name = f"{case.get('classname')} {case.get('name')}"
                said = (end.text or "").strip() or end.get("message") or end.get("type") or ""
                tests.append((name, shared(said)))
                break
    return tests


def main():
    if len(sys.argv) != 2:
        sys.exit(f"usage: {sys.argv[0]} <junit.xml>")
    report = sys.argv[1]
    try:
        tests = failed(report)
    except (FileNotFoundError, ET.ParseError) as why:
        found = "no file" if isinstance(why, FileNotFoundError) else f"no XML ({why})"
        written = [
            (
                "error",
                "No report of the tests",
                f"nextest left no report to read at {report}, where there is {found}: "
                "`just test` failed before nextest's run ended, as where the build fails. "
                "Its log has why.",
            )
        ]
    else:
        written = annotations(tests) if tests else [
            (
                "error",
                "No failed test in the report",
                f"The report at {report} names no failed test: `just test` failed after "
                "nextest's run, in the doctests. Its log has which.",
            )
        ]
    for kind, title, message in written:
        print(f"::{kind} title={property_of(title)}::{data(message)}")


if __name__ == "__main__":
    main()
