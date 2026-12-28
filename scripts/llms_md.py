#!/usr/bin/env python3
"""Generate and verify Markdown versions of built HTML pages, plus llms.txt.

  llms_md.py build SITE_DIR --base-url URL --title T --summary S [--exclude GLOB]...
  llms_md.py check SITE_DIR --base-url URL [--exclude GLOB]...

SITE_DIR is the built output that gets deployed, so new pages are covered
automatically. `about/index.html` gets `about/index.md`; `x.html` gets `x.md`.
404 pages and meta-refresh redirect stubs are not content and are skipped.
"""

import argparse
import fnmatch
import re
import sys
from html.parser import HTMLParser
from pathlib import Path
from urllib.parse import quote, unquote, urljoin, urlsplit

VOID = {"area", "base", "br", "col", "embed", "hr", "img", "input", "link",
        "meta", "source", "track", "wbr"}
DROP = {"script", "style", "nav", "noscript", "template", "svg", "iframe",
        "button", "form", "select", "dialog", "head"}
BLOCK = {"address", "article", "aside", "blockquote", "body", "dd", "details",
         "div", "dl", "dt", "figcaption", "figure", "footer", "h1", "h2", "h3",
         "h4", "h5", "h6", "header", "hr", "li", "main", "ol", "p", "pre",
         "section", "summary", "table", "tbody", "td", "tfoot", "th", "thead",
         "tr", "ul", "html"}
# md-book's previous/next page buttons sit inside <main> but are navigation.
DROP_CLASSES = {"nav-footer"}
PIPE_TABLE = re.compile(r"\s*\|[^\n]*\n[ \t]*\|[ \t:|-]*---")
BEGIN = "<!-- llms-md: generated page list -->"


class Node:
    def __init__(self, tag, attrs=()):
        self.tag, self.attrs, self.kids = tag, dict(attrs), []


class Tree(HTMLParser):
    def __init__(self, text):
        super().__init__(convert_charrefs=True)
        self.root = Node("#root")
        self.stack = [self.root]
        self.feed(text)
        self.close()

    def handle_starttag(self, tag, attrs):
        # Implied end tags, so unclosed <p>/<li>/<td> do not nest forever.
        closes = {"li": {"li"}, "tr": {"tr", "td", "th"}, "td": {"td", "th"},
                  "th": {"td", "th"}, "dt": {"dt", "dd"}, "dd": {"dt", "dd"}}
        if tag in BLOCK and self.stack[-1].tag == "p":
            self.stack.pop()
        while self.stack[-1].tag in closes.get(tag, ()):
            self.stack.pop()
        node = Node(tag, attrs)
        self.stack[-1].kids.append(node)
        if tag not in VOID:
            self.stack.append(node)

    def handle_startendtag(self, tag, attrs):
        self.stack[-1].kids.append(Node(tag, attrs))

    def handle_endtag(self, tag):
        for i in range(len(self.stack) - 1, 0, -1):
            if self.stack[i].tag == tag:
                del self.stack[i:]
                return

    def handle_data(self, data):
        self.stack[-1].kids.append(data)


def walk(node):
    yield node
    for kid in node.kids:
        if isinstance(kid, Node):
            yield from walk(kid)


def hidden(node):
    return (node.tag in DROP or "hidden" in node.attrs
            or DROP_CLASSES & set((node.attrs.get("class") or "").split())
            or node.attrs.get("aria-hidden") == "true")


def text_of(node, raw=False):
    out = []
    for kid in node.kids:
        if isinstance(kid, str):
            out.append(kid)
        elif raw or not hidden(kid):
            out.append("\n" if kid.tag == "br" else text_of(kid, raw))
    return "".join(out)


def content_root(tree):
    for tag in ("main", "body"):
        found = [n for n in walk(tree) if n.tag == tag]
        if len(found) == 1:
            return found[0]
    return tree


def inline(node, base, space=r"\s+"):
    out = []
    for kid in node.kids:
        if isinstance(kid, str):
            out.append(re.sub(space, " ", kid))
        elif not hidden(kid):
            out.append(inline_element(kid, base, space))
    return "".join(out)


def inline_element(node, base, space):
    tag = node.tag
    if tag == "br":
        return "\n"
    if tag == "img":
        return image(node, base)
    if tag in ("code", "kbd", "samp"):
        return code_span(node)
    if tag in BLOCK:
        return "\n\n" + blocks(node, base) + "\n\n"
    body = inline(node, base, space)
    lead = " " if body[:1].isspace() else ""
    tail = " " if body[-1:].isspace() else ""
    return f"{lead}{decorate(node, body.strip(), base)}{tail}"


def image(node, base):
    alt, src = node.attrs.get("alt"), node.attrs.get("src")
    return f"![{alt}]({urljoin(base, src)})" if alt and src else ""


def code_span(node):
    code = text_of(node).strip()
    fence = "``" if "`" in code else "`"
    return f"{fence}{code}{fence}" if code else ""


def decorate(node, core, base):
    """Wrap inline text in the Markdown for its element."""
    if not core:
        return core
    href = node.attrs.get("href") or ""
    # md-book renders landing-page links as <sl-button href>.
    if node.tag in ("a", "sl-button") and href and not href.startswith(("#", "javascript:")):
        return f"[{' '.join(core.split())}]({urljoin(base, href)})"
    mark = {"strong": "**", "b": "**", "em": "*", "i": "*"}.get(node.tag, "")
    return f"{mark}{core}{mark}"


def tidy(text):
    lines = [line.strip() for line in text.split("\n")]
    return "\n".join(lines).strip()


def is_inline(node):
    return (isinstance(node, str) or node.tag not in BLOCK and not hidden(node)
            and not any(n.tag in BLOCK for n in walk(node)))


def blocks(node, base):
    """Render a block-level node's children as Markdown blocks."""
    out, run = [], []

    def flush():
        if run:
            holder = Node("span")
            holder.kids = list(run)
            out.append(tidy(inline(holder, base)))
            run.clear()

    for kid in node.kids:
        if is_inline(kid):
            run.append(kid)
            continue
        flush()
        if not hidden(kid):
            out.append(block(kid, base))
    flush()
    return "\n\n".join(part for part in out if part)


def block(node, base):
    """Render one block-level element."""
    if re.fullmatch(r"h[1-6]", node.tag):
        text = " ".join(inline(node, base).split())
        return "#" * int(node.tag[1]) + " " + text if text else ""
    if node.tag == "p" and PIPE_TABLE.match(text_of(node)):
        # md-book leaves pipe tables as paragraph text; keep the row breaks.
        return tidy(inline(node, base, r"[^\S\n]+"))
    renderers = {"pre": code_block, "ul": item_list, "ol": item_list,
                 "table": table, "blockquote": quotation,
                 "hr": lambda *_: "---"}
    return renderers.get(node.tag, blocks)(node, base)


def code_block(node, base):
    code = text_of(node).strip("\n")
    cls = " ".join((n.attrs.get("class") or "") + " " + (n.attrs.get("data-lang") or "")
                   for n in walk(node))
    lang = re.search(r"language-([\w+-]+)", cls)
    fence = "~~~" if "```" in code else "```"
    return f"{fence}{lang.group(1) if lang else ''}\n{code}\n{fence}"


def item_list(node, base):
    items = []
    entries = (k for k in node.kids if isinstance(k, Node) and k.tag == "li")
    for n, li in enumerate(entries, 1):
        marker = f"{n}. " if node.tag == "ol" else "- "
        body = blocks(li, base).replace("\n\n", "\n")
        if body:
            items.append(marker + body.replace("\n", "\n" + " " * len(marker)))
    return "\n".join(items)


def table_row(node, base):
    return [" ".join(inline(c, base).split()).replace("|", "\\|")
            for c in node.kids if isinstance(c, Node) and c.tag in ("td", "th")]


def table(node, base):
    rows = [table_row(n, base) for n in walk(node) if n.tag == "tr"]
    rows = [r for r in rows if r]
    if not rows:
        return ""
    width = max(map(len, rows))
    rows = [r + [""] * (width - len(r)) for r in rows]
    rows.insert(1, ["---"] * width)
    return "\n".join("| " + " | ".join(r) + " |" for r in rows)


def quotation(node, base):
    body = blocks(node, base)
    return "\n".join("> " + line if line else ">" for line in body.split("\n")) if body else ""


def pages(site, excludes):
    """Yield (html_path, md_relpath, url_path, tree) for every content page."""
    for path in sorted(site.rglob("*.html")):
        rel = path.relative_to(site).as_posix()
        if path.name == "404.html" or rel.startswith("404/"):
            continue
        if any(fnmatch.fnmatch(rel, pat) for pat in excludes):
            continue
        tree = Tree(path.read_text(encoding="utf-8", errors="replace")).root
        if any(n.tag == "meta" and n.attrs.get("http-equiv", "").lower() == "refresh"
               and re.match(r"\s*[0-5]\s*;\s*url=", n.attrs.get("content", ""), re.I)
               for n in walk(tree)):
            continue
        url = rel[: -len("index.html")] if path.name == "index.html" else rel
        yield path, rel[:-5] + ".md", url, tree


def meta(tree, url):
    title = next((" ".join(text_of(n, raw=True).split())
                  for n in walk(tree) if n.tag == "title"), "")
    desc = next((n.attrs.get("content") or "" for n in walk(tree)
                 if n.tag == "meta" and n.attrs.get("name") == "description"), "")
    return title or url or "Home", " ".join(desc.split())


def label(text):
    return text.replace("[", "(").replace("]", ")")


def build(site, base, title, summary, excludes):
    sections = {}
    found = list(pages(site, excludes))
    tops = {url.split("/")[0] for _, _, url, _ in found if "/" in url.rstrip("/")}
    for _, md_rel, url, tree in found:
        page_url = urljoin(base, quote(url))
        page_title, desc = meta(tree, url)
        body = blocks(content_root(tree), page_url)
        if not re.search(r"^# ", body, re.M):
            body = f"# {page_title}\n\n{body}"
        (site / md_rel).write_text(f"{body.strip()}\n\nSource: {page_url}\n", encoding="utf-8")
        top = url.split("/")[0]
        section = top.replace("-", " ").title() if top in tops else "Pages"
        item = f"- [{label(page_title)}]({urljoin(base, quote(md_rel))})"
        sections.setdefault(section, []).append(f"{item}: {desc}" if desc else item)

    llms = site / "llms.txt"
    # A hand-written llms.txt is kept; the generated list is appended below it.
    head = llms.read_text(encoding="utf-8").split(BEGIN)[0].rstrip() if llms.exists() else ""
    head = head or f"# {title}\n\n> {summary}"
    order = sorted(sections, key=lambda s: (s != "Pages", s))
    body = "\n\n".join(f"## {s}\n\n" + "\n".join(sections[s]) for s in order)
    llms.write_text(f"{head}\n\n{BEGIN}\n\n{body}\n", encoding="utf-8")
    return len(found)


def words(text):
    return set(re.findall(r"[^\W_]{3,}", text.lower()))


def visible_words(tree):
    """Page words, extracted without the Markdown renderer."""
    out = []

    def visit(node):
        for kid in node.kids:
            if isinstance(kid, str):
                out.append(kid)
            elif not hidden(kid):
                visit(kid)
                out.append(" ")

    visit(content_root(tree))
    return words("".join(out))


def llms_format_errors(text, links):
    if not text.strip():
        return ["llms.txt: missing or empty"]
    lines = text.lstrip("\ufeff").strip().split("\n")
    problems = [
        (not lines[0].startswith("# "), "first line is not an H1 title"),
        (sum(line.startswith("# ") for line in lines) > 1, "more than one H1"),
        (not any(line.startswith("## ") for line in lines), "no H2 section"),
        (not links, "no Markdown link list"),
    ]
    return [f"llms.txt: {message}" for failed, message in problems if failed]


def local_links(site, base, links):
    """Return (site-relative link targets, errors for broken ones)."""
    local, errors = set(), []
    for link in sorted(links):
        url = urlsplit(urljoin(base, link))
        if url.netloc != urlsplit(base).netloc:
            continue
        rel = unquote(url.path).removeprefix(urlsplit(base).path).lstrip("/")
        target = site / rel
        if target.is_dir() or rel == "":
            target = target / "index.html"
        if not target.is_file():
            errors.append(f"llms.txt: broken link {link}")
        local.add(rel)
    return local, errors


def markdown_error(md, tree):
    """Why this Markdown file is not a version of the page, or None."""
    body = md.read_text(encoding="utf-8")
    # Headings count as content: some pages consist of headings only. Lost
    # body text is caught by the word comparison below.
    if not re.sub(r"^Source:.*$", "", body, flags=re.M).strip():
        return "empty"
    if re.match(r"\s*<(!doctype|html|head|body)\b", body, re.I):
        return "is HTML, not Markdown"
    want = visible_words(tree)
    if want and len(want & words(body)) / len(want) < 0.8:
        return "does not correspond to its page"
    return None


def page_errors(site, md_rel, url, tree, linked):
    md = site / md_rel
    if not md.is_file():
        return [f"{url or '/'}: no Markdown version ({md_rel})"]
    problem = markdown_error(md, tree)
    errors = [f"{md_rel}: {problem}"] if problem else []
    if md_rel not in linked:
        errors.append(f"llms.txt: {md_rel} is not linked")
    return errors


def sitemap_errors(site, base, urls):
    """Every sitemap entry must be a page we checked (or a deliberate skip)."""
    errors = []
    for sitemap in site.glob("sitemap*.xml"):
        for loc in re.findall(r"<loc>\s*([^<\s]+)", sitemap.read_text(encoding="utf-8")):
            rel = unquote(urlsplit(loc).path).removeprefix(urlsplit(base).path).lstrip("/")
            if rel.endswith(".xml") or rel in urls:
                continue
            candidates = [rel, f"{rel.rstrip('/')}/index.html".lstrip("/"), f"{rel}.html"]
            if not any((site / c).is_file() for c in candidates):
                errors.append(f"sitemap: {loc} has no built page")
    return errors


def check(site, base, excludes):
    llms = site / "llms.txt"
    text = llms.read_text(encoding="utf-8") if llms.is_file() else ""
    links = set(re.findall(r"^\s*[-*] \[[^\]]*\]\(([^)\s]+)\)", text, re.M))
    errors = llms_format_errors(text, links)
    linked, broken = local_links(site, base, links)
    errors += broken
    urls = set()
    for _, md_rel, url, tree in pages(site, excludes):
        urls.add(url)
        errors += page_errors(site, md_rel, url, tree, linked)
    if not urls:
        errors.append("no HTML pages found; wrong SITE_DIR?")
    return len(urls), errors + sitemap_errors(site, base, urls)


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("command", choices=["build", "check"])
    ap.add_argument("site", type=Path)
    ap.add_argument("--base-url", required=True)
    ap.add_argument("--title", default="")
    ap.add_argument("--summary", default="")
    ap.add_argument("--exclude", action="append", default=[])
    args = ap.parse_args(argv)
    base = args.base_url.rstrip("/") + "/"
    if args.command == "build":
        if not args.title or not args.summary:
            ap.error("build needs --title and --summary")
        n = build(args.site, base, args.title, args.summary, args.exclude)
        print(f"llms-md: wrote {n} Markdown pages and llms.txt")
        return 0
    n, errors = check(args.site, base, args.exclude)
    for error in errors:
        print(f"llms-md: {error}", file=sys.stderr)
    print(f"llms-md: checked {n} pages, {len(errors)} problems")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
