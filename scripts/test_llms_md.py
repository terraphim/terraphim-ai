"""Run: python3 -m unittest discover -s <this directory> -p 'test_llms_md.py'"""

import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import llms_md  # noqa: E402

BASE = "https://example.test/"
PAGE = """<!doctype html><html><head><title>{title}</title>
<meta name="description" content="About {title}"></head><body>
<nav><a href="/">Home</a></nav><main><h1>{title}</h1>
<p>Knowledge graphs for <a href="/docs/">engineers</a> with <code>automata</code>.</p>
<ul><li>first item<li>second item</ul><pre><code class="language-rust">fn main() {{}}</code></pre>
<table><tr><th>Name</th><th>Value</th></tr><tr><td>alpha</td><td>beta</td></tr></table>
</main></body></html>"""


class LlmsMdTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.site = Path(tmp.name)
        self.write("index.html", PAGE.format(title="Home"))
        self.write("docs/index.html", PAGE.format(title="Docs"))
        self.write("docs/start.html", PAGE.format(title="Start"))
        self.write("404.html", "<html><body>missing</body></html>")
        self.write("old/index.html", '<meta http-equiv="refresh" content="0; url=/docs/">')

    def write(self, rel, text):
        path = self.site / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def build(self):
        return llms_md.main(["build", str(self.site), "--base-url", BASE,
                             "--title", "Example", "--summary", "An example."])

    def errors(self):
        return llms_md.check(self.site, BASE, [])[1]

    def test_valid_build_passes(self):
        self.build()
        self.assertEqual(self.errors(), [])
        self.assertEqual(llms_md.main(["check", str(self.site), "--base-url", BASE]), 0)
        md = (self.site / "docs/start.md").read_text()
        for part in ("# Start", "[engineers](https://example.test/docs/)", "`automata`",
                     "- first item\n- second item", "```rust\nfn main() {}", "| alpha | beta |"):
            self.assertIn(part, md)
        self.assertNotIn("[Home]", md)
        self.assertFalse((self.site / "404.md").exists())
        self.assertFalse((self.site / "old/index.md").exists())

    def test_rebuild_is_idempotent_and_keeps_hand_written_intro(self):
        self.write("llms.txt", "# Mine\n\n> Curated.\n")
        self.build()
        first = (self.site / "llms.txt").read_text()
        self.build()
        self.assertEqual((self.site / "llms.txt").read_text(), first)
        self.assertTrue(first.startswith("# Mine\n\n> Curated.\n"))

    def test_new_page_without_markdown_fails(self):
        self.build()
        self.write("new/index.html", PAGE.format(title="New"))
        self.assertIn("new/: no Markdown version (new/index.md)", self.errors())
        self.assertEqual(llms_md.main(["check", str(self.site), "--base-url", BASE]), 1)

    def test_unlinked_page_fails(self):
        self.build()
        llms = self.site / "llms.txt"
        llms.write_text("\n".join(line for line in llms.read_text().split("\n")
                                  if "docs/start.md" not in line))
        self.assertEqual(self.errors(), ["llms.txt: docs/start.md is not linked"])

    def test_empty_html_or_unrelated_markdown_fails(self):
        self.build()
        for body, expected in (("", "empty"), ("<!DOCTYPE html><p>x</p>", "is HTML"),
                               ("# Docs\n\nsomething else entirely\n", "does not correspond")):
            (self.site / "docs/index.md").write_text(body)
            self.assertTrue(any(expected in e for e in self.errors()), (body, self.errors()))

    def test_broken_link_and_invalid_llms_fail(self):
        self.build()
        llms = self.site / "llms.txt"
        llms.write_text(llms.read_text() + "- [Gone](gone.md)\n")
        self.assertIn("llms.txt: broken link gone.md", self.errors())
        llms.write_text("<!DOCTYPE html>")
        self.assertIn("llms.txt: first line is not an H1 title", self.errors())
        llms.unlink()
        self.assertIn("llms.txt: missing or empty", self.errors())

    def test_md_book_buttons_keep_links_and_drop_pager(self):
        self.write("index.html", """<html><head><title>Home</title></head><body><main>
<h1>Home</h1><sl-card><h3 slot="header">Guide</h3>
<sl-button href="docs/">Read More</sl-button></sl-card>
<div class="nav-footer"><sl-button href="docs/start.html">Next chapter</sl-button></div>
</main></body></html>""")
        self.build()
        md = (self.site / "index.md").read_text()
        self.assertIn("[Read More](https://example.test/docs/)", md)
        self.assertNotIn("Next chapter", md)
        self.assertEqual(self.errors(), [])

    def test_heading_only_page_passes_but_dropped_body_fails(self):
        self.write("index.html", "<html><head><title>Empty page</title></head>"
                                 "<body><main><h1>Empty page</h1></main></body></html>")
        self.build()
        self.assertEqual(self.errors(), [])
        (self.site / "docs/index.md").write_text("# Docs\n\nSource: x\n")
        self.assertEqual(self.errors(), ["docs/index.md: does not correspond to its page"])

    def test_unrendered_pipe_table_keeps_its_rows(self):
        self.write("index.html", "<html><head><title>T</title></head><body><main><h1>T</h1>"
                                 "<p>| Name | Value |\n|------|:-----:|\n| <code>a</code> | "
                                 "<strong>b</strong> |</p></main></body></html>")
        self.build()
        self.assertIn("| Name | Value |\n|------|:-----:|\n| `a` | **b** |",
                      (self.site / "index.md").read_text())
        self.assertEqual(self.errors(), [])

    def test_sitemap_entry_without_page_fails(self):
        self.build()
        self.write("sitemap.xml", f"<urlset><url><loc>{BASE}docs/</loc></url>"
                                  f"<url><loc>{BASE}ghost/</loc></url></urlset>")
        self.assertEqual(self.errors(), [f"sitemap: {BASE}ghost/ has no built page"])


if __name__ == "__main__":
    unittest.main()
