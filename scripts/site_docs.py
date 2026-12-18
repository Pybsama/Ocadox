#!/usr/bin/env python3
"""Make the website's /docs page from README.md.

    python3 scripts/site_docs.py            writes docs/docs/index.html

The README is the manual, so the docs page is always the README: the Docs
page workflow runs this and commits the result whenever the README changes. No packages needed; it reads the
Markdown the README uses (headings, paragraphs, lists, tables, code blocks,
quotes, links, `code`, **bold** and *italics*).
"""
import html
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
REPO = "https://github.com/kennethyork/Ocadox"


def slug(text, seen):
    s = re.sub(r"[^a-z0-9]+", "-", re.sub(r"<[^>]+>|`", "", text).lower()).strip("-") or "section"
    base, n = s, 2
    while s in seen:
        s = f"{base}-{n}"
        n += 1
    seen.add(s)
    return s


def link_target(url):
    """README links point into the repo; on the site they go to GitHub."""
    if re.match(r"^(https?:|mailto:|#)", url):
        return url
    return f"{REPO}/blob/main/{url.lstrip('./')}"


def inline(text):
    # Links and pictures first (their text may hold `code`), then code spans,
    # kept away from the other rules.
    held = []

    def hold(html_text):
        held.append(html_text)
        return f"\x00{len(held) - 1}\x00"

    text = re.sub(r"!\[([^\]]*)\]\(([^)\s]+)\)", lambda m: hold(f'<img src="{html.escape(raw_target(m[2]))}" alt="{html.escape(m[1])}" loading="lazy">'), text)
    text = re.sub(r"\[([^\]]+)\]\(([^)\s]+)\)", lambda m: hold(f'<a href="{html.escape(link_target(m[2]))}">{inline(m[1])}</a>'), text)
    out = spans(text)
    return re.sub(r"\x00(\d+)\x00", lambda m: held[int(m[1])], out)


def raw_target(url):
    """Pictures in the repo, served as files rather than GitHub's page for them."""
    if re.match(r"^https?:", url):
        return url
    return f"https://raw.githubusercontent.com/kennethyork/Ocadox/main/{url.lstrip('./')}"


def spans(text):
    parts = re.split(r"(`[^`]+`)", text)
    out = []
    for p in parts:
        if p.startswith("`") and p.endswith("`") and len(p) > 1:
            out.append(f"<code>{html.escape(p[1:-1])}</code>")
            continue
        p = html.escape(p, quote=False)
        p = re.sub(r"&lt;(https?://[^\s&]+)&gt;", r'<a href="\1">\1</a>', p)
        p = re.sub(r"\*\*([^*]+)\*\*", r"<strong>\1</strong>", p)
        p = re.sub(r"(?<![\w*])\*([^*\n]+)\*(?![\w*])", r"<em>\1</em>", p)
        p = re.sub(r"(?<![\w_])_([^_\n]+)_(?![\w_])", r"<em>\1</em>", p)
        out.append(p)
    return "".join(out)


def render(md):
    lines = md.split("\n")
    out, toc, seen = [], [], set()
    i = 0
    para = []

    def flush():
        if para:
            out.append(f"<p>{inline(' '.join(l.strip() for l in para))}</p>")
            para.clear()

    while i < len(lines):
        line = lines[i]
        # Fenced code
        m = re.match(r"^(\s*)```(\w*)", line)
        if m:
            flush()
            lang = m[2]
            body = []
            i += 1
            while i < len(lines) and not re.match(r"^\s*```", lines[i]):
                body.append(lines[i][len(m[1]):] if lines[i].startswith(m[1]) else lines[i])
                i += 1
            i += 1
            cls = f' class="lang-{lang}"' if lang else ""
            out.append(f'<pre><code{cls}>{html.escape(chr(10).join(body))}</code></pre>')
            continue
        # Headings
        m = re.match(r"^(#{1,4})\s+(.*)", line)
        if m:
            flush()
            level, text = len(m[1]), m[2].strip()
            if level == 1:
                i += 1
                continue  # the page has its own title
            sid = slug(text, seen)
            out.append(f'<h{level} id="{sid}"><a class="anchor" href="#{sid}">{inline(text)}</a></h{level}>')
            toc.append((level, sid, re.sub(r"<[^>]+>", "", inline(text))))
            i += 1
            continue
        # Tables
        if line.startswith("|") and i + 1 < len(lines) and re.match(r"^\|[\s:|-]+\|\s*$", lines[i + 1]):
            flush()
            cells = lambda l: [c.strip() for c in l.strip().strip("|").split("|")]
            head = cells(line)
            i += 2
            rows = []
            while i < len(lines) and lines[i].startswith("|"):
                rows.append(cells(lines[i]))
                i += 1
            out.append('<div class="table"><table><thead><tr>' + "".join(f"<th>{inline(c)}</th>" for c in head) + "</tr></thead><tbody>"
                       + "".join("<tr>" + "".join(f"<td>{inline(c)}</td>" for c in r) + "</tr>" for r in rows) + "</tbody></table></div>")
            continue
        # Quotes
        if line.startswith(">"):
            flush()
            q = []
            while i < len(lines) and lines[i].startswith(">"):
                q.append(lines[i][1:].strip())
                i += 1
            out.append(f"<blockquote><p>{inline(' '.join(q))}</p></blockquote>")
            continue
        # Lists (nested by indentation)
        m = re.match(r"^(\s*)([-*]|\d+[.)])\s+(.*)", line)
        if m:
            flush()
            out.append(render_list(lines, i))
            i = render_list.end
            continue
        if not line.strip():
            flush()
            i += 1
            continue
        if re.match(r"^\s*(---|\*\*\*)\s*$", line):
            flush()
            out.append("<hr>")
            i += 1
            continue
        para.append(line)
        i += 1
    flush()
    return "\n".join(out), toc


def render_list(lines, i):
    """A list starting at line i, with nested lists by indentation."""
    first = re.match(r"^(\s*)([-*]|\d+[.)])\s+", lines[i])
    indent = len(first[1])
    tag = "ol" if first[2][0].isdigit() else "ul"
    items = []
    while i < len(lines):
        m = re.match(r"^(\s*)([-*]|\d+[.)])\s+(.*)", lines[i])
        if m and len(m[1]) == indent:
            items.append([m[3]])
            i += 1
            continue
        if m and len(m[1]) > indent:
            items[-1].append(render_list(lines, i))
            i = render_list.end
            continue
        # A wrapped line belongs to the item above.
        if lines[i].strip() and lines[i].startswith(" " * (indent + 2)) and items and not re.match(r"^\s*```", lines[i]):
            items[-1][0] += " " + lines[i].strip()
            i += 1
            continue
        break
    render_list.end = i
    body = "".join("<li>" + inline(it[0]) + "".join(it[1:]) + "</li>" for it in items)
    return f"<{tag}>{body}</{tag}>"


def nav(toc):
    out, open_sub = [], False
    for level, sid, text in toc:
        if level == 2:
            if open_sub:
                out.append("</ul></li>")
                open_sub = False
            elif out:
                out.append("</li>")
            out.append(f'<li><a href="#{sid}">{html.escape(text)}</a>')
        elif level == 3:
            if not open_sub:
                out.append("<ul>")
                open_sub = True
            out.append(f'<li><a href="#{sid}">{html.escape(text)}</a></li>')
    out.append("</ul></li>" if open_sub else "</li>")
    return "".join(out)


PAGE = """<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Docs: Ocadox</title>
<meta name="description" content="How to install, set up and use Ocadox, the coding agent for local models: models, the brain, the terminal, the phone, VPS and rented GPUs, pictures, video and voices.">
<meta name="theme-color" content="#152048">
<link rel="icon" href="../icon.png">
<link rel="stylesheet" href="../site.css">
</head>
<body class="docs-page">
<header class="bar">
  <a class="mark" href="../" aria-label="Ocadox home"><img src="../icon.png" alt="" width="28" height="28">ocadox</a>
  <nav aria-label="Site">
    <a href="../#how">How it works</a>
    <a href="../#install">Install</a>
    <a href="./" aria-current="page">Docs</a>
    <a href="https://github.com/kennethyork/Ocadox">GitHub</a>
  </nav>
</header>
<div class="docs">
  <aside class="docs-nav" aria-label="Contents">
    <label class="docs-find"><span class="visually-hidden">Find a section</span><input id="find" type="search" placeholder="Find a section" autocomplete="off"></label>
    <ul id="toc">{nav}</ul>
  </aside>
  <article class="docs-body" id="top">
    <h1>Docs</h1>
    <p class="section-lede">Everything Ocadox does and how to set it up. This page is the project's README, so it's always current with the code. <a href="{repo}/blob/main/README.md">Edit it on GitHub</a>.</p>
    {body}
  </article>
</div>
<footer class="foot">
  <p>Ocadox is open source under the GNU AGPL v3. Made by <a href="https://kennethyork.com">Kenneth York</a>.</p>
  <p><a href="{repo}">Source</a> <a href="{repo}/releases">Releases</a> <a href="{repo}/issues">Report a problem</a></p>
</footer>
<script>
// Narrow the contents to sections whose names match what you type.
const find = document.getElementById('find');
find.addEventListener('input', () => {{
  const q = find.value.trim().toLowerCase();
  document.querySelectorAll('#toc li').forEach(li => {{
    li.hidden = q && !li.textContent.toLowerCase().includes(q);
  }});
}});
// Show where you are in the contents.
const links = new Map([...document.querySelectorAll('#toc a')].map(a => [a.getAttribute('href').slice(1), a]));
const seen = new IntersectionObserver(es => es.forEach(e => {{
  if (!e.isIntersecting) return;
  links.forEach(a => a.removeAttribute('aria-current'));
  const a = links.get(e.target.id);
  if (a) a.setAttribute('aria-current', 'location');
}}), {{ rootMargin: '0px 0px -75% 0px' }});
document.querySelectorAll('.docs-body h2[id], .docs-body h3[id]').forEach(h => seen.observe(h));
</script>
</body>
</html>
"""


def main():
    md = (ROOT / "README.md").read_text(encoding="utf-8")
    body, toc = render(md)
    out = ROOT / "docs" / "docs" / "index.html"
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(PAGE.format(nav=nav(toc), body=body, repo=REPO), encoding="utf-8")
    print(f"Wrote {out.relative_to(ROOT)}: {sum(1 for t in toc if t[0] == 2)} sections, {len(toc)} headings.")


if __name__ == "__main__":
    sys.exit(main())
