"""The examples and signatures in the documentation are true.

Each page of docs/wiki/writing runs from top to bottom in an empty directory, as a
reader would follow it:

* a ```csv name.csv``` or ```json name.json``` block is written to that file;
* a ```python signature``` block is compared with the installed package;
* every other ```python``` block runs, and prints the ```text``` block that follows it.

On the other pages listed here, only blocks followed by their output run. A PDF that a page
links to is in the directory too.
"""
import ast
import contextlib
import inspect
import io
import os
import re
import shutil
import tempfile
import unittest
from pathlib import Path

import iresiphi as rsp

DOCS = Path(__file__).resolve().parents[1]
WRITING = sorted((DOCS / "docs" / "wiki" / "writing").glob("*.md"))
GUIDES = [DOCS / "docs" / "authoring.md", DOCS / "docs" / "wiki" / "README.md",
          DOCS / "docs" / "wiki" / "builders" / "runtime-bindings-policy.md"]
PDF_LINK = re.compile(r"\]\(([^)]+\.pdf)\)")
BLOCK = re.compile(r"^```(\w+)(?: ([^\n]+))?\n(.*?)^```$", re.M | re.S)


def blocks(page):
    """The fenced blocks of a page: language, the word after it, text, and line number."""
    text = page.read_text(encoding="utf-8")
    return [(found[1], found[2], found[3], text.count("\n", 0, found.start()) + 2) for found in BLOCK.finditer(text)]


def parameters(function):
    return [(p.name, p.kind, p.default) for p in inspect.signature(function).parameters.values()]


class Reference(unittest.TestCase):
    def follow(self, page, only_with_output=False):
        listed = blocks(page)
        names = {"__name__": "__main__"}
        ran = 0
        here = os.getcwd()
        with tempfile.TemporaryDirectory() as directory:
            for link in PDF_LINK.findall(page.read_text(encoding="utf-8")):
                shutil.copy((page.parent / link).resolve(), directory)
            os.chdir(directory)
            try:
                for (language, word, text, line), after in zip(listed, [*listed[1:], (None,) * 4]):
                    if language in ("csv", "json") and word:
                        Path(word).write_text(text, encoding="utf-8")
                    if language != "python" or word or (only_with_output and after[0] != "text"):
                        continue
                    printed = io.StringIO()
                    with self.subTest(page=page.name, line=line), contextlib.redirect_stdout(printed):
                        # Blank lines in front, so that a traceback names the line of the page.
                        exec(compile("\n" * (line - 1) + text, str(page), "exec"), names)
                        self.assertEqual(printed.getvalue(), after[2] if after[0] == "text" else "")
                    ran += 1
            finally:
                os.chdir(here)
        return ran

    def test_every_example_of_the_reference_prints_what_it_says(self):
        self.assertEqual(len(WRITING), 6)
        for page in WRITING:
            ran = self.follow(page)
            self.assertTrue(ran or page.name == "README.md", page.name)

    def test_every_example_with_its_output_in_the_guides_prints_it(self):
        for page in GUIDES:
            self.assertTrue(self.follow(page, only_with_output=True), page.name)

    def test_every_signature_is_the_one_the_package_has(self):
        described = set()  # in the reference; a guide describes its own helpers
        for page in [*WRITING, *GUIDES]:
            for language, word, text, line in blocks(page):
                if (language, word) != ("python", "signature"):
                    continue
                for signature in text.splitlines():
                    if signature.startswith("class "):
                        continue  # what a subclass of Record takes; see Record.__init_subclass__
                    called, arguments = signature.split("(", 1)
                    function = eval(called, {"rsp": rsp, "Expr": rsp.Expr, "Record": rsp.Record})
                    ast.parse(signature.replace(", *,", ",").replace("*others", "others"))
                    written = eval(f"lambda {arguments.removesuffix(')')}: None")
                    with self.subTest(page=page.name, line=line, signature=signature):
                        self.assertEqual(parameters(written), parameters(function))
                    if page in WRITING:
                        described.add(called.split(".", 1)[1])
        # Everything a recipe is written with has an entry.
        authored = {name for name in rsp.__all__ if getattr(getattr(rsp, name), "__module__", "") == "iresiphi.authoring"}
        methods = {name for name, value in vars(rsp.Expr).items()
                   if inspect.isfunction(value) and not name.startswith("_")}
        self.assertEqual(authored - {"Record", "Field", "Expr", "Output"} | methods | {"lookup", "details"}, described)


if __name__ == "__main__":
    unittest.main()
