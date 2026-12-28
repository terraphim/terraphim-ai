#!/usr/bin/env python3
"""Generate and verify Markdown versions of built HTML pages, plus llms.txt.

  llms_md.py build SITE_DIR --base-url URL --title T --summary S [--exclude GLOB]...
  llms_md.py check SITE_DIR --base-url URL [--exclude GLOB]...

SITE_DIR is the built output that gets deployed, so new pages are covered
automatically. `about/index.html` gets `about/index.md`; `x.html` gets `x.md`. When the site
already ships `about.md` beside `about/`, that file is the page's Markdown.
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
DROP = {"script", "style", "nav", "template", "svg", "iframe",
        "head"}
BLOCK = {"address", "article", "aside", "blockquote", "body", "dd", "details",
         "div", "dl", "dt", "figcaption", "figure", "footer", "h1", "h2", "h3",
         "h4", "h5", "h6", "header", "hr", "li", "main", "ol", "p", "pre",
         "section", "summary", "table", "tbody", "td", "tfoot", "th", "thead",
         "tr", "ul", "html"}
BEGIN = "<!-- llms-md: generated page list -->"
# md-book's previous/next page buttons sit inside <main> but are navigation.
DROP_CLASSES = {"nav-footer"}
PIPE_TABLE = re.compile(r"\s*\|[^\n]*\n[ \t]*\|[ \t:|-]*---")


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
    # The `hidden` attribute is not a reason to drop content: tab panels and
    # download lists carry it until a script reveals them.
    return (node.tag in DROP or node.attrs.get("aria-hidden") == "true"
            or bool(DROP_CLASSES & set((node.attrs.get("class") or "").split())))


# Tables that mark yes/partial/no with an icon alone would otherwise lose it.
ICON_WORDS = {"fa-check": "Yes", "fa-minus": "Partial", "fa-xmark": "No", "fa-times": "No"}


def cell_text(cell, base):
    text = " ".join(inline(cell, base).split())
    if not text:
        classes = {c for n in walk(cell) for c in (n.attrs.get("class") or "").split()}
        text = " ".join(word for icon, word in ICON_WORDS.items() if icon in classes)
    return text.replace("|", "\\|")


def text_of(node, raw=False):
    out = []
    for kid in node.kids:
        if isinstance(kid, str):
            out.append(kid)
        elif raw or not hidden(kid):
            out.append("\n" if kid.tag == "br" else text_of(kid, raw))
    return "".join(out)


def input_text(node):
    kind = node.attrs.get("type", "text").lower()
    if kind == "hidden":
        return ""
    if kind in ("submit", "button"):
        return f" {node.attrs.get('value', '')} "
    name = node.attrs.get("aria-label") or node.attrs.get("placeholder")
    return f" (Field: {name}) " if name else ""


def content_root(tree):
    for tag in ("main", "body"):
        found = [n for n in walk(tree) if n.tag == tag]
        if len(found) == 1:
            return found[0]
    return tree


def spaced(kids):
    """Children, with a space between adjacent elements (laid out by CSS only)."""
    previous = None
    for kid in kids:
        if isinstance(kid, Node) and isinstance(previous, Node):
            yield " "
        yield kid
        previous = kid


def plain_text(text, space):
    """Page text as Markdown: no tags, and no literal fence that opens a code block."""
    text = re.sub(space, " ", text).replace("<", "\\<")
    return re.sub(r"```+|~~~+", lambda run: "".join("\\" + c for c in run[0]), text)


def inline(node, base, space=r"\s+"):
    out = []
    for kid in spaced(node.kids):
        if isinstance(kid, str):
            out.append(plain_text(kid, space))
        elif not hidden(kid):
            out.append(inline_element(kid, base, space))
    return "".join(out)


def inline_element(node, base, space):
    tag = node.tag
    if tag == "br":
        return "\n"
    if tag == "input":
        return input_text(node)
    if tag == "option":
        return f" {' '.join(text_of(node).split())};"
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
    if not (alt and src):
        return ""
    return f"![{label(alt).replace('<', chr(92) + '<')}]({urljoin(base, src)})"


def code_span(node):
    code = text_of(node).strip()
    fence = "``" if "`" in code else "`"
    return f"{fence}{code}{fence}" if code else ""


def target(node):
    """The href of a link that leads somewhere, else ''."""
    href = node.attrs.get("href") or ""
    return "" if href.startswith(("#", "javascript:")) else href


def decorate(node, core, base):
    """Wrap inline text in the Markdown for its element."""
    if not core:
        return core
    # md-book renders landing-page links as <sl-button href>.
    if node.tag in ("a", "sl-button") and target(node):
        return f"[{' '.join(core.split())}]({urljoin(base, target(node))})"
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
    if node.tag == "a" and target(node):
        return card_link(node, base)
    renderers = {"pre": code_block, "ul": item_list, "ol": item_list,
                 "table": table, "blockquote": quotation,
                 "hr": lambda *_: "---"}
    return renderers.get(node.tag, blocks)(node, base)


def card_link(node, base):
    """A card link wrapping headings and paragraphs: keep its target."""
    body = blocks(node, base)
    if not body:
        return ""
    url = urljoin(base, target(node))
    linked, n = re.subn(r"^(#{1,6} )(?!.*\]\()(.+)$",
                        lambda m: f"{m[1]}[{label(m[2])}]({url})",
                        body, count=1, flags=re.M)
    return linked if n else f"{body}\n\n<{url}>"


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
    return [cell_text(c, base)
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
        sibling = url.rstrip("/") + ".md"
        shipped = (url.endswith("/") and (site / sibling).is_file()
                   and not (site / (url.rstrip("/") + ".html")).is_file())
        yield path, sibling if shipped else rel[:-5] + ".md", url, tree


def meta(tree, url):
    title = next((" ".join(text_of(n, raw=True).split())
                  for n in walk(tree) if n.tag == "title"), "")
    desc = next((n.attrs.get("content") or "" for n in walk(tree)
                 if n.tag == "meta" and n.attrs.get("name") == "description"), "")
    return (title or url or "Home").replace("<", "\\<"), " ".join(desc.split()).replace("<", "\\<")


def label(text):
    return text.replace("[", "(").replace("]", ")")


def is_authored(site, path, md_rel, authored):
    rel = path.relative_to(site).as_posix()
    return md_rel != rel[:-5] + ".md" or any(fnmatch.fnmatch(rel, p) for p in authored)


def write_markdown(site, base, page, authored):
    path, md_rel, url, tree = page
    # Hand-written Markdown (--authored, or a shipped sibling) is only linked.
    if (site / md_rel).is_file() and is_authored(site, path, md_rel, authored):
        return
    page_url = urljoin(base, quote(url))
    body = blocks(content_root(tree), page_url)
    if not re.search(r"^# ", body, re.M):
        body = f"# {meta(tree, url)[0]}\n\n{body}"
    (site / md_rel).write_text(f"{body.strip()}\n\nSource: {page_url}\n", encoding="utf-8")


def page_sections(base, found, head):
    """llms.txt list items by section, leaving out links the intro already has."""
    sections = {}
    tops = {url.split("/")[0] for _, _, url, _ in found if "/" in url.rstrip("/")}
    for _, md_rel, url, tree in found:
        link = urljoin(base, quote(md_rel))
        if f"]({link})" in head:
            continue
        page_title, desc = meta(tree, url)
        top = url.split("/")[0]
        section = top.replace("-", " ").title() if top in tops else "Pages"
        item = f"- [{label(page_title)}]({link})"
        sections.setdefault(section, []).append(f"{item}: {desc}" if desc else item)
    return sections


def build(site, base, title, summary, excludes, authored=()):
    found = list(pages(site, excludes))
    for path in stale_markdown(site, base, {md_rel for _, md_rel, _, _ in found}):
        path.unlink()
    llms = site / "llms.txt"
    # A hand-written llms.txt is kept; the generated list is appended below it.
    head = llms.read_text(encoding="utf-8").split(BEGIN)[0].rstrip() if llms.exists() else ""
    for page in found:
        write_markdown(site, base, page, authored)
    sections = page_sections(base, found, head)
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


def text_blocks(tree):
    """Page text split at block boundaries, extracted without the Markdown renderer."""
    out, run = [], []

    def flush():
        out.append("".join(run))
        run.clear()

    def visit(node):
        for kid in node.kids:
            if isinstance(kid, str):
                run.append(kid)
            elif not hidden(kid):
                edge = flush if kid.tag in BLOCK else lambda: None
                edge()
                visit(kid)
                edge()

    visit(content_root(tree))
    flush()
    return out


def letters(text):
    """Text reduced to letters and digits, without link and image targets."""
    text = re.sub(r"!\[[^\]]*\]\([^)\s]*\)|<https?://[^>\s]*>|\]\([^)\s]*\)", "", text)
    return "".join(re.findall(r"[^\W_]+", text.lower()))


def missing_block(tree, markdown):
    """The first block of page text that the Markdown lacks or has out of order."""
    have, start = letters(markdown), 0
    for text in text_blocks(tree):
        want = letters(text)
        found = have.find(want, start)
        if found < 0:
            return " ".join(text.split())[:60]
        start = found + len(want)
    return None


LINK_ITEM = re.compile(r"^\s*[-*] \[(?:[^\[\]]|\[[^\]]*\])*\]\(([^)\s]+)\)")
# Any tag, comment or doctype. Autolinks (<https://...>) and escaped \\< do not match.
HTML_TAG = re.compile(r"(?<!\\)<(!--|!doctype\b|/?[a-z][a-z0-9-]*(?=[\s/>]))", re.I)


def prose(markdown):
    """Markdown with fenced and inline code removed."""
    text = re.sub(r"^[ \t>]*(?:(?:[-*]|\d+\.)[ \t]+)?(```+|~~~+).*?^[ \t>]*\1[ \t]*$", "",
                  markdown, flags=re.M | re.S)
    return re.sub(r"(?<![`\\])(`+)(?!`)(?:(?!\n\s*\n).)+?(?<!`)\1(?!`)", "", text, flags=re.S)


def section_item(line, current, sections, links):
    """Record one line under an H2; return an error if it is not a link item."""
    if line.strip() == BEGIN:
        return []
    if match := LINK_ITEM.match(line):
        sections[current] += 1
        links.add(match[1])
        return []
    return [f"llms.txt: section '{current}' has a line that is not a link "
            f"item: {line.strip()[:60]}"]


def parse_llms(text):
    """Return (errors, links listed under an H2) for an llms.txt document."""
    errors, links, sections = [], set(), {}
    lines = [line for line in text.lstrip("\ufeff").strip().split("\n") if line.strip()]
    if not lines:
        return ["llms.txt: missing or empty"], links
    if not lines[0].startswith("# "):
        errors.append("llms.txt: first line is not an H1 title")
    if len(lines) < 2 or not lines[1].startswith(">") or not lines[1].lstrip("> ").strip():
        errors.append("llms.txt: no blockquote summary after the title")
    if sum(line.startswith("# ") for line in prose(text).split("\n")) > 1:
        errors.append("llms.txt: more than one H1")
    current = None
    for line in lines[1:]:
        if line.startswith("## "):
            current = line[3:]
            sections.setdefault(current, 0)
        elif current is not None:
            errors += section_item(line, current, sections, links)
    if HTML_TAG.search(prose(text).replace(BEGIN, "")):
        errors.append("llms.txt: contains HTML")
    if not sections:
        errors.append("llms.txt: no H2 section")
    errors += [f"llms.txt: section '{name}' has no link list" for name, n in sections.items() if not n]
    return errors, links


def resolves(site, base, url, external, redirects):
    """Whether a same-site URL is served by a file in the built directory."""
    path = unquote(urlsplit(url).path)
    rel = path.removeprefix(urlsplit(base).path).lstrip("/")
    if any(fnmatch.fnmatch(rel, p) for p in external) or path.rstrip("/") in redirects:
        return True
    options = [rel, f"{rel.rstrip('/')}/index.html".lstrip("/"), f"{rel.rstrip('/')}.html"]
    return any((site / c).is_file() for c in options)


def redirect_sources(site):
    path = site / "_redirects"
    lines = path.read_text(encoding="utf-8").splitlines() if path.is_file() else []
    return {line.split()[0].rstrip("/") for line in lines
            if line.strip() and not line.startswith("#")}


def targets(markdown):
    """Link, image and autolink destinations outside code."""
    text = prose(markdown)
    return set(re.findall(r"\]\(([^)\s]+)\)", text)) | set(re.findall(r"<(https?://[^>\s]+)>", text))


def stale_markdown(site, base, current):
    """Generated Markdown (it ends in a Source line) whose page no longer exists."""
    mark = re.compile(r"\nSource: " + re.escape(base) + r"\S*\s*\Z")
    return [p for p in sorted(site.rglob("*.md"))
            if p.relative_to(site).as_posix() not in current
            and mark.search(p.read_text(encoding="utf-8", errors="replace"))]


def unlisted_markdown(site, current, local, excludes):
    """Every deployed Markdown file is a page's counterpart, listed, or excluded."""
    for path in sorted(site.rglob("*.md")):
        rel = path.relative_to(site).as_posix()
        if rel not in current and rel not in local and not any(
                fnmatch.fnmatch(rel, p) for p in excludes):
            yield rel


def anchors(path):
    tree = Tree(path.read_text(encoding="utf-8", errors="replace")).root
    return {value for n in walk(tree)
            for value in (n.attrs.get("id"), n.attrs.get("name") if n.tag == "a" else None)
            if value}


def missing_anchor(site, base, url):
    """Whether a link to an HTML page names a fragment that page does not have."""
    parts = urlsplit(url)
    fragment = unquote(parts.fragment)
    if fragment in ("", "top") or fragment.startswith((":~:", "/", "!")):
        return False
    rel = unquote(parts.path).removeprefix(urlsplit(base).path).lstrip("/")
    for option in (rel, f"{rel.rstrip('/')}/index.html".lstrip("/"), f"{rel.rstrip('/')}.html"):
        if option.endswith(".html") and (site / option).is_file():
            return fragment not in anchors(site / option)
    return False


def link_checker(site, base, external):
    redirects = redirect_sources(site)
    host = urlsplit(base).netloc

    def broken(link, parent):
        url = urljoin(parent, link)
        parts = urlsplit(url)
        return (parts.scheme in ("http", "https") and parts.netloc == host
                and (not resolves(site, base, url, external, redirects)
                     or missing_anchor(site, base, url)))

    return broken


def local_paths(base, links):
    """Site-relative paths of the same-host links."""
    urls = (urlsplit(urljoin(base, link)) for link in links)
    return {unquote(u.path).removeprefix(urlsplit(base).path).lstrip("/")
            for u in urls if u.netloc == urlsplit(base).netloc}


def markdown_error(body, tree, authored):
    """Why this Markdown is not a version of the page, or None."""
    content = re.sub(r"^(#.*|Source:.*)$", "", body, flags=re.M).strip()
    # A page that consists of headings only is not empty.
    if not body.strip() or (not content and visible_words(tree) - words(body)):
        return "empty"
    if HTML_TAG.search(prose(body)):
        return "is HTML, not Markdown"
    want = visible_words(tree)
    if want and len(want & words(body)) / len(want) < 0.8:
        return "does not correspond to its page"
    # Generated Markdown must be complete; hand-written Markdown may reword.
    lost = None if authored else missing_block(tree, body)
    return f"incomplete, page text missing: {lost!r}" if lost else None


def page_errors(site, base, page, authored, broken, aggregate=()):
    path, md_rel, url, tree = page
    md = site / md_rel
    if not md.is_file():
        return [f"{url or '/'}: no Markdown version ({md_rel})"]
    body = md.read_text(encoding="utf-8")
    problem = markdown_error(body, tree, is_authored(site, path, md_rel, authored))
    errors = [f"{md_rel}: {problem}"] if problem else []
    # An aggregate page repeats other pages, each of which has its links checked.
    rel = path.relative_to(site).as_posix()
    if any(fnmatch.fnmatch(rel, p) for p in aggregate):
        return errors
    page_url = urljoin(base, quote(url))
    return errors + [f"{md_rel}: broken link {link}"
                     for link in sorted(targets(body)) if broken(link, page_url)]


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


# Ratchet for broken links that predate the check: listed ones are tolerated,
# new ones fail, and an entry that no longer matches must be removed.
def known_pairs(path):
    if not path:
        return set()
    lines = path.read_text(encoding="utf-8").splitlines()
    return {tuple(line.split("\t", 1)) for line in lines if line and not line.startswith("#")}


def ratchet(errors, known):
    """Drop listed broken links from errors; report entries that no longer apply."""
    listed = {f"{page}: broken link {link}": (page, link) for page, link in known}
    stale = sorted(listed.keys() - set(errors))
    return ([e for e in errors if e not in listed]
            + [f"known-broken list: remove stale entry ({e})" for e in stale])


def check(site, base, excludes, authored=(), external=(), known=(), aggregate=()):
    llms = site / "llms.txt"
    text = llms.read_text(encoding="utf-8") if llms.is_file() else ""
    errors, links = parse_llms(text)
    broken = link_checker(site, base, external)
    errors += [f"llms.txt: broken link {link}" for link in sorted(targets(text)) if broken(link, base)]
    local = local_paths(base, links)
    urls, current = set(), set()
    for page in pages(site, excludes):
        urls.add(page[2])
        current.add(page[1])
        errors += page_errors(site, base, page, authored, broken, aggregate)
        if (site / page[1]).is_file() and page[1] not in local:
            errors.append(f"llms.txt: {page[1]} is not linked")
    if not urls:
        errors.append("no HTML pages found; wrong SITE_DIR?")
    errors += [f"{p.relative_to(site).as_posix()}: orphaned Markdown, its page no longer exists"
               for p in stale_markdown(site, base, current)]
    stale = {p.relative_to(site).as_posix() for p in stale_markdown(site, base, current)}
    errors += [f"{rel}: Markdown file is not linked in llms.txt"
               for rel in unlisted_markdown(site, current, local, excludes) if rel not in stale]
    errors += sitemap_errors(site, base, urls)
    return len(urls), ratchet(errors, set(known)) if known else errors


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("command", choices=["build", "check"])
    ap.add_argument("site", type=Path)
    ap.add_argument("--base-url", required=True)
    ap.add_argument("--title", default="")
    ap.add_argument("--summary", default="")
    ap.add_argument("--exclude", action="append", default=[])
    ap.add_argument("--authored", action="append", default=[],
                    help="HTML glob whose existing Markdown is a hand-written source")
    ap.add_argument("--external-path", action="append", default=[],
                    help="path glob served outside SITE_DIR (dynamic route); say why in a comment")
    ap.add_argument("--aggregate-page", action="append", default=[],
                    help="HTML glob repeating other pages; its own links are not resolved; say why")
    ap.add_argument("--known-broken", type=Path,
                    help="file of page<TAB>link pairs already broken; it may only shrink")
    args = ap.parse_args(argv)
    base = args.base_url.rstrip("/") + "/"
    if args.command == "build":
        if not args.title or not args.summary:
            ap.error("build needs --title and --summary")
        n = build(args.site, base, args.title, args.summary, args.exclude, args.authored)
        print(f"llms-md: wrote {n} Markdown pages and llms.txt")
        return 0
    known = known_pairs(args.known_broken)
    n, errors = check(args.site, base, args.exclude, args.authored, args.external_path, known,
                      args.aggregate_page)
    if known:
        print(f"llms-md: {len(known)} known broken links listed in {args.known_broken}")
    for error in errors:
        print(f"llms-md: {error}", file=sys.stderr)
    print(f"llms-md: checked {n} pages, {len(errors)} problems")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
