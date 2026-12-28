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

    def test_hidden_panels_and_icon_cells_are_kept(self):
        self.write("tabs/index.html", "<html><body><main><h1>Tabs</h1>"
                   '<div hidden><a href="/dl/">Linux download</a></div><table>'
                   '<tr><th>Local</th><td><i class="fa-solid fa-check" aria-hidden="true"></i></td></tr>'
                   "</table></main></body></html>")
        self.write("dl/index.html", PAGE.format(title="Downloads"))
        self.build()
        md = (self.site / "tabs/index.md").read_text()
        self.assertIn("[Linux download](https://example.test/dl/)", md)
        self.assertIn("| Local | Yes |", md)
        self.assertEqual(self.errors(), [])

    def test_heading_only_page_is_not_empty(self):
        self.write("embed.html", "<html><body><header><h1>Embed example</h1></header>"
                                 "<div></div></body></html>")
        self.build()
        self.assertEqual(self.errors(), [])

    def test_authored_markdown_is_not_overwritten(self):
        source = "# Start\n\nKnowledge graphs for engineers with automata, first item second item, fn main Name Value alpha beta\n"
        self.write("docs/start.md", source)
        llms_md.main(["build", str(self.site), "--base-url", BASE, "--title", "Example",
                      "--summary", "An example.", "--authored", "docs/*.html"])
        self.assertEqual((self.site / "docs/start.md").read_text(), source)
        self.assertEqual(self.errors(), [])

    def test_rebuild_is_idempotent_and_keeps_hand_written_intro(self):
        self.write("llms.txt", "# Mine\n\n> Curated.\n")
        self.build()
        first = (self.site / "llms.txt").read_text()
        self.build()
        self.assertEqual((self.site / "llms.txt").read_text(), first)
        self.assertTrue(first.startswith("# Mine\n\n> Curated.\n"))

    def test_links_wrapping_blocks_keep_their_target(self):
        self.write("cards.html", "<html><body><main><h1>Cards</h1>"
                   '<a class="card" href="/docs/"><span>core</span><h3>Docs card</h3><p>Read it.</p></a>'
                   '<a href="/docs/start.html"><div>No heading here</div></a></main></body></html>')
        self.build()
        md = (self.site / "cards.md").read_text()
        self.assertIn("### [Docs card](https://example.test/docs/)", md)
        self.assertIn("No heading here\n\n<https://example.test/docs/start.html>", md)
        self.assertEqual(self.errors(), [])

    def test_shipped_sibling_markdown_is_used_and_not_listed_twice(self):
        source = "# Docs\n\nKnowledge graphs for engineers with automata. first item second " \
                 "item fn main Name Value alpha beta\n"
        self.write("docs.md", source)
        self.write("llms.txt", f"# Mine\n\n> Curated.\n\n## Posts\n\n- [Docs]({BASE}docs.md)\n")
        self.build()
        self.assertEqual((self.site / "docs.md").read_text(), source)
        self.assertFalse((self.site / "docs/index.md").exists())
        self.assertEqual((self.site / "llms.txt").read_text().count("docs.md"), 1)
        self.assertEqual(self.errors(), [])
        (self.site / "docs.md").unlink()
        self.assertIn("docs/: no Markdown version (docs/index.md)", self.errors())

    def test_adjacent_inline_elements_stay_separate_words(self):
        self.write("tags.html", "<html><body><main><h1>Tags</h1><div><span>Rust</span>"
                   '<span>AI</span></div><p><a href="/docs/">One</a><a href="/">Two</a></p>'
                   "</main></body></html>")
        self.build()
        md = (self.site / "tags.md").read_text()
        self.assertIn("Rust AI", md)
        self.assertIn("[One](https://example.test/docs/) [Two](https://example.test/)", md)

    def test_llms_without_blockquote_or_section_links_fails(self):
        self.build()
        llms = self.site / "llms.txt"
        good = llms.read_text()
        llms.write_text(good.replace("> An example.\n", ""))
        self.assertEqual(self.errors(), ["llms.txt: no blockquote summary after the title"])
        llms.write_text(good + "\n## Empty\n")
        self.assertEqual(self.errors(), ["llms.txt: section 'Empty' has no link list"])
        llms.write_text("# T\n\n> S.\n\n" + "- [Docs](docs/index.md)\n## X\n- [Home](index.md)\n")
        self.assertIn("llms.txt: docs/index.md is not linked", self.errors())

    def test_html_fragments_fail_but_code_and_literal_brackets_pass(self):
        self.write("tags.html", "<html><body><main><h1>Tags</h1><p>Use &lt;div&gt; and "
                   "<code>&lt;span&gt;</code> here.</p><pre>&lt;p&gt;x&lt;/p&gt;</pre></main></body></html>")
        self.build()
        self.assertEqual(self.errors(), [])
        md = self.site / "tags.md"
        md.write_text(md.read_text() + "\n<div>Tags use and here</div>\n")
        self.assertEqual(self.errors(), ["tags.md: is HTML, not Markdown"])

    def test_broken_link_inside_markdown_fails(self):
        self.write("shot.html", '<html><body><main><h1>Shot</h1><img src="/a.png" alt="shot">'
                   '<a href="/docs">ok</a><a href="/api/x">api</a></main></body></html>')
        self.build()
        self.assertEqual(llms_md.check(self.site, BASE, [], external=["api/*"])[1],
                         ["shot.md: broken link https://example.test/a.png"])
        self.write("a.png", "x")
        self.assertEqual(llms_md.check(self.site, BASE, [], external=["api/*"])[1], [])

    def test_visible_control_text_is_kept(self):
        self.write("form.html", '<html><body><main><h1>Claim</h1><form><input placeholder="Your email">'
                   '<input type="submit" value="Send it"><button>Claim My Forge</button></form></main></body></html>')
        self.build()
        md = (self.site / "form.md").read_text()
        for part in ("(Field: Your email)", "Send it", "Claim My Forge"):
            self.assertIn(part, md)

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

    def test_unrendered_pipe_table_keeps_its_rows(self):
        self.write("index.html", "<html><head><title>T</title></head><body><main><h1>T</h1>"
                                 "<p>| Name | Value |\n|------|:-----:|\n| <code>a</code> | "
                                 "<strong>b</strong> |</p></main></body></html>")
        self.build()
        self.assertIn("| Name | Value |\n|------|:-----:|\n| `a` | **b** |",
                      (self.site / "index.md").read_text())
        self.assertEqual(self.errors(), [])

    def test_dropping_any_one_paragraph_fails(self):
        paragraphs = ["Knowledge graphs help engineers.", "Engineers help knowledge graphs.",
                      "Run it <em>to</em>day, un<b>believ</b>able.", "No."]
        self.write("long.html", "<html><body><main><h1>Long</h1>"
                   + "".join(f"<p>{p}</p>" for p in paragraphs)
                   + "<p>Knowledge graphs help engineers.</p></main></body></html>")
        self.build()
        self.assertEqual(self.errors(), [])
        md = self.site / "long.md"
        good = md.read_text()
        parts = good.split("\n\n")
        for index in range(1, len(parts) - 1):
            md.write_text("\n\n".join(parts[:index] + parts[index + 1:]))
            self.assertEqual(len(self.errors()), 1, parts[index])

    def test_reordered_paragraphs_fail(self):
        self.write("two.html", "<html><body><main><h1>Two</h1><p>alpha beta</p>"
                               "<p>gamma delta</p></main></body></html>")
        self.build()
        md = self.site / "two.md"
        md.write_text(md.read_text().replace("alpha beta\n\ngamma delta", "gamma delta\n\nalpha beta"))
        self.assertEqual(self.errors(), ["two.md: incomplete, page text missing: 'gamma delta'"])

    def test_raw_html_counterpart_fails(self):
        self.build()
        words = "Docs Knowledge graphs for engineers with automata first item second item"
        for tag in ("main", "article", "p", "div", "h1"):
            (self.site / "docs/index.md").write_text(f"<{tag}>{words}</{tag}>\n")
            self.assertEqual(self.errors(), ["docs/index.md: is HTML, not Markdown"], tag)

    def test_known_broken_links_are_tolerated_but_only_shrink(self):
        self.write("old.html", '<html><body><main><h1>Old</h1><a href="/gone">gone</a></main></body></html>')
        self.build()
        listed = self.site.parent / f"{self.site.name}.known"
        self.addCleanup(listed.unlink, missing_ok=True)
        listed.write_text("# pre-existing\nold.md\thttps://example.test/gone\n")
        args = ["check", str(self.site), "--base-url", BASE, "--known-broken", str(listed)]
        self.assertEqual(llms_md.main(args), 0)
        self.write("new.html", '<html><body><main><h1>New</h1><a href="/nope">x</a></main></body></html>')
        self.build()
        self.assertEqual(llms_md.main(args), 1)
        (self.site / "new.html").unlink()
        self.write("gone.html", PAGE.format(title="Gone"))
        self.build()
        known = llms_md.known_pairs(listed)
        self.assertEqual(llms_md.check(self.site, BASE, [], known=known)[1],
                         ["known-broken list: remove stale entry "
                          "(old.md: broken link https://example.test/gone)"])

    def test_noscript_instructions_are_kept(self):
        self.write("app.html", "<html><body><main><h1>App</h1><noscript><p>Run the installer "
                   "from a terminal instead.</p></noscript></main></body></html>")
        self.build()
        self.assertIn("Run the installer from a terminal instead.",
                      (self.site / "app.md").read_text())

    def test_missing_anchor_fails(self):
        self.write("anchor.html", '<html><body><main><h1>Anchor</h1><p><a href="/docs/#top">ok</a> '
                   '<a href="/docs/start.html#setup">setup</a></p></main></body></html>')
        self.build()
        self.assertEqual(self.errors(),
                         ["anchor.md: broken link https://example.test/docs/start.html#setup"])
        start = self.site / "docs/start.html"
        start.write_text(start.read_text().replace("<h1>", '<h1 id="setup">'))
        self.build()
        self.assertEqual(self.errors(), [])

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

    def test_sitemap_entry_without_page_fails(self):
        self.build()
        self.write("sitemap.xml", f"<urlset><url><loc>{BASE}docs/</loc></url>"
                                  f"<url><loc>{BASE}ghost/</loc></url></urlset>")
        self.assertEqual(self.errors(), [f"sitemap: {BASE}ghost/ has no built page"])

    def test_empty_blockquote_and_other_block_tags_fail(self):
        self.build()
        llms = self.site / "llms.txt"
        good = llms.read_text()
        llms.write_text(good.replace("> An example.", ">"))
        self.assertEqual(self.errors(), ["llms.txt: no blockquote summary after the title"])
        llms.write_text(good)
        md = self.site / "docs/start.md"
        body = md.read_text()
        for tag in ("aside", "dl", "figure", "details"):
            md.write_text(f"{body}\n<{tag}>x</{tag}>\n")
            self.assertEqual(self.errors(), ["docs/start.md: is HTML, not Markdown"], tag)

    def test_wrapped_or_comment_prefixed_html_and_missing_page_link_fail(self):
        self.build()
        md = self.site / "docs/start.md"
        body = md.read_text()
        for wrapped in (f"<!-- c -->\n<html>\n{body}", f"<main><p>{body}</p></main>",
                        f"<article>\n{body}", f"<p>{body}"):
            md.write_text(wrapped)
            self.assertEqual(self.errors(), ["docs/start.md: is HTML, not Markdown"], wrapped[:20])
        md.write_text(f"{body}\n[Gone](missing/index.md)\n")
        self.assertEqual(self.errors(), ["docs/start.md: broken link missing/index.md"])

    def test_any_html_tag_fails_whatever_the_provenance(self):
        self.build()
        md = self.site / "docs/start.md"
        good = md.read_text()
        for tag in ("aside", "details", "canvas", "dialog", "time", "my-widget"):
            md.write_text(good.replace("# Start", f"# Start\n\n<{tag}>x</{tag}>"))
            self.assertIn("docs/start.md: is HTML, not Markdown", self.errors(), tag)
            self.assertIn("docs/start.md: is HTML, not Markdown",
                          llms_md.check(self.site, BASE, [], authored=["docs/*"])[1], tag)

    def test_llms_sections_hold_only_link_items(self):
        self.build()
        llms = self.site / "llms.txt"
        good = llms.read_text()
        for line in ("Not a list.", "### Nested", "<div>x</div>"):
            llms.write_text(good + line + "\n")
            self.assertTrue(any("not a link item" in e for e in self.errors()), line)

    def test_missing_autolink_target_fails(self):
        self.write("auto.html", "<html><body><main><h1>Auto</h1>"
                   '<a href="/gone/"><div>Card without heading</div></a></main></body></html>')
        self.build()
        self.assertEqual(self.errors(), ["auto.md: broken link https://example.test/gone/"])

    def test_orphaned_generated_markdown_fails_and_rebuild_removes_it(self):
        self.build()
        (self.site / "docs/start.html").unlink()
        llms = self.site / "llms.txt"
        llms.write_text("\n".join(x for x in llms.read_text().split("\n") if "start.md" not in x))
        self.write("NOTES.md", "# Notes\n")
        self.assertEqual(self.errors(),
                         ["docs/start.md: orphaned Markdown, its page no longer exists",
                          "NOTES.md: Markdown file is not linked in llms.txt"])
        self.build()
        self.assertFalse((self.site / "docs/start.md").exists())
        self.assertTrue((self.site / "NOTES.md").exists())
        self.assertEqual(self.errors(), ["NOTES.md: Markdown file is not linked in llms.txt"])
        self.assertEqual(llms_md.check(self.site, BASE, ["NOTES.md"])[1], [])

    def test_literal_fence_in_page_text_does_not_open_a_code_block(self):
        # md-book can leave a fence as paragraph text; unescaped it would pair
        # with a later real fence and turn the code inside into prose.
        self.write("fence.html", "<html><body><main><h1>Fence</h1>"
                                 "<p>```schema\nname: search</p><p>~~~</p><h2>Code</h2>"
                                 "<pre><code>let a: Vec&lt;f64&gt; = b;\n&lt;div x&gt;</code></pre>"
                                 '<p><a href="/docs/">Docs</a></p></main></body></html>')
        self.build()
        self.assertIn("\\`\\`\\`schema", (self.site / "fence.md").read_text())
        self.assertEqual(self.errors(), [])

    def test_aggregate_page_skips_only_link_resolution(self):
        self.write("print.html", "<html><body><main><h1>All</h1><p>Start here.</p>"
                                 '<a href="start.html">Start</a></main></body></html>')
        self.build()
        self.assertEqual(self.errors(), ["print.md: broken link https://example.test/start.html"])
        args = ["check", str(self.site), "--base-url", BASE, "--aggregate-page", "print.html"]
        self.assertEqual(llms_md.main(args), 0)
        (self.site / "print.md").write_text("# All\n")
        self.assertEqual(llms_md.main(args), 1)

if __name__ == "__main__":
    unittest.main()
