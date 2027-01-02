#!/usr/bin/env python3
"""Static SEO and accessibility audit for the built documentation portal (no network, no external services).

Usage:
  python3 tools/seo_audit.py --dist website/dist [--site-url URL]
  python3 tools/seo_audit.py --self-test

Exit: 0 pass, 1 findings (a required check failed, or the score is under the threshold), 2 usage or IO error.

RUBRIC (fixed before any page existed; the threshold is 98/100 and is never lowered)
-----------------------------------------------------------------------------------
The score is 100 * earned_weight / total_weight, where every check below is counted once per page (the
per-page checks) or once for the whole site (the site checks). A check passes for a page when it raises no
finding on that page. The run PASSES only when (a) no REQUIRED check has a finding anywhere and (b) the
score is >= 98.00. An ADVISORY finding lowers the score only; it never decides the run on its own.

Per-page REQUIRED checks (a finding fails the run):
  title          6  exactly one non-empty <title>
  description    6  a non-empty <meta name="description">
  canonical      8  one <link rel="canonical"> that is an absolute URL, same origin as the site, and points
                    at this very page (path equal, query and fragment ignored)
  jsonld        14  at least one <script type="application/ld+json"> that parses as JSON, and the set of
                    @type values in it holds every type this page kind requires (see PAGE KINDS)
  opengraph      8  og:title, og:description, og:type, og:url and og:image, all non-empty, and og:image is
                    same-origin (a remote card is a third-party request)
  headings      10  exactly one non-empty <h1>, the first heading is that <h1>, and no heading level jumps
                    (a heading may go down by at most one level from the previous one)
  lang           4  <html lang="..."> holds a language tag such as `en`
  links         12  every internal link and anchor resolves inside the build output: the target file exists
                    and, when the link carries a fragment, that id exists in the target page
  third_party   10  zero third-party or tracking subresources: every <script src>, stylesheet/preload
                    <link href>, <img src>, <iframe>, <video>, <audio>, <source> and <embed> is same-origin;
                    no inline script holds an absolute http(s) URL, `document.cookie`, `navigator.sendBeacon`
                    or a tracking token (analytics, telemetry, tracker, pixel, beacon, collect)
  banner         6  the page shows the maturity banner verbatim:
                    `Pre-alpha v0.1.0-alpha.1 - not yet externally security-audited` (with an em dash)

Per-page ADVISORY checks (score only):
  noindex        2  no <meta name="robots"> or <meta name="googlebot"> that contains `noindex`
  img_alt        2  every <img> carries an `alt` attribute (an empty one is allowed for decoration)
  title_len      2  the <title> is at most 70 characters
  desc_len       2  the meta description is at most 160 characters

Site REQUIRED checks (a finding fails the run):
  sitemap        8  sitemap.xml parses, every <loc> is an absolute same-origin URL, and the set of <loc>
                    values equals the set of canonical URLs of the built pages (nothing missing, nothing extra)
  robots         4  robots.txt exists, names a user agent, does not `Disallow: /` for every agent, and its
                    `Sitemap:` line is the site's sitemap

PAGE KINDS (from the URL path; the required JSON-LD types follow the portal specification)
  /                          home     SoftwareApplication + ProgrammingLanguage
  /recipes/<slug>            recipe   HowTo + SoftwareSourceCode
  /runbooks/<slug>           runbook  HowTo + SoftwareSourceCode
  /errors/<code>             error    TechArticle
  /articles/<slug>           article  TechArticle
  anything else              page     WebPage (listing pages, /quickstart, /play, /install, /search, ...)

What is NOT checked, on purpose: no network call is made, so a remote URL is never fetched; no rendering
engine is used, so a page that only breaks in a browser is not seen here.
"""
import argparse
import json
import os
import re
import shutil
import sys
import tempfile
from html.parser import HTMLParser
from urllib.parse import unquote, urlsplit
import xml.etree.ElementTree as ET

BANNER = "Pre-alpha v0.1.0-alpha.1 \u2014 not yet externally security-audited"
THRESHOLD = 98.0
TRACKING_TOKENS = ("analytics", "telemetry", "tracker", "pixel", "beacon", "collect")
SUBRESOURCE_TAGS = ("img", "iframe", "video", "audio", "source", "embed")
HEADINGS = ("h1", "h2", "h3", "h4", "h5", "h6")
LANG_RE = re.compile(r"^[A-Za-z]{2,3}(-[A-Za-z0-9]{1,8})*$")

# name, weight, required, per_page
CHECKS = (
    ("title", 6, True, True),
    ("description", 6, True, True),
    ("canonical", 8, True, True),
    ("jsonld", 14, True, True),
    ("opengraph", 8, True, True),
    ("headings", 10, True, True),
    ("lang", 4, True, True),
    ("links", 12, True, True),
    ("third_party", 10, True, True),
    ("banner", 6, True, True),
    ("noindex", 2, False, True),
    ("img_alt", 2, False, True),
    ("title_len", 2, False, True),
    ("desc_len", 2, False, True),
    ("sitemap", 8, True, False),
    ("robots", 4, True, False),
    ("public_boundary", 4, True, False),
)
WEIGHT = {name: w for name, w, _req, _pp in CHECKS}
REQUIRED = {name: req for name, _w, req, _pp in CHECKS}
PER_PAGE = {name: pp for name, _w, _req, pp in CHECKS}

_MACOS_HOME = "/" + "Users" + "/"
_LINUX_HOME = "/" + "home" + "/"
PUBLIC_BOUNDARY_RES = (
    ("backlog id", re.compile(r"\bB-\d{2,4}\b")),
    ("wave id", re.compile(r"\btw\d{1,3}\b")),
    ("private governance file", re.compile(r"\b(?:AGENTS|CLAUDE|START_HERE|BACKLOG|BOARD|DECISIONS_INDEX)\.md\b")),
    ("unformatted object", re.compile(r"\[object Object\]")),
    ("host home path", re.compile(re.escape(_MACOS_HOME) + r"|" + re.escape(_LINUX_HOME))),
)

KIND_TYPES = {
    "home": ("SoftwareApplication", "ProgrammingLanguage"),
    "recipe": ("HowTo", "SoftwareSourceCode"),
    "runbook": ("HowTo", "SoftwareSourceCode"),
    "error": ("TechArticle",),
    "article": ("TechArticle",),
    "page": ("WebPage",),
}


def page_kind(path):
    """Return (kind, required JSON-LD types) for a URL path such as `/recipes/001-x/`."""
    segs = [s for s in path.split("/") if s]
    if not segs:
        return "home", KIND_TYPES["home"]
    if segs[0] in ("recipes", "runbooks") and len(segs) >= 2:
        return segs[0][:-1], KIND_TYPES[segs[0][:-1]]
    if segs[0] in ("errors", "articles") and len(segs) >= 2:
        return segs[0][:-1], KIND_TYPES[segs[0][:-1]]
    return "page", KIND_TYPES["page"]


class PageParser(HTMLParser):
    """Collects the facts the audit needs from one HTML page."""

    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.lang = None
        self.title = []
        self.headings = []          # (level, text)
        self.metas = []
        self.links = []             # (rel tokens, href)
        self.anchors = []           # href of every <a>
        self.ids = set()
        self.subresources = []      # (tag, url)
        self.scripts = []           # {"src", "type", "text"}
        self.imgs = []              # {"src", "alt"}
        self.jsonld_raw = []
        self.text = []
        self._tag = None            # tag whose text is being collected
        self._buf = None
        self._script = None

    def handle_starttag(self, tag, attrs):
        a = dict(attrs)
        if a.get("id"):
            self.ids.add(a["id"])
        if tag == "html":
            self.lang = a.get("lang")
        elif tag == "title":
            self._tag, self._buf = "title", []
        elif tag in HEADINGS:
            self._tag, self._buf = tag, []
        elif tag == "script":
            self._script = {"src": a.get("src"), "type": (a.get("type") or "").strip().lower(), "text": []}
            self._tag, self._buf = "script", self._script["text"]
            if a.get("src"):
                self.subresources.append(("script", a["src"]))
        elif tag == "a":
            if a.get("name"):
                self.ids.add(a["name"])
            if a.get("href") is not None:
                self.anchors.append(a["href"])
        elif tag == "img":
            self.imgs.append({"src": a.get("src"), "alt": a.get("alt")})
            if a.get("src"):
                self.subresources.append(("img", a["src"]))
        elif tag == "link":
            rel = (a.get("rel") or "").lower().split()
            self.links.append((rel, a.get("href")))
            if a.get("href") and ("stylesheet" in rel or "preload" in rel or "modulepreload" in rel):
                self.subresources.append(("link", a["href"]))
        elif tag == "meta":
            self.metas.append(a)
        elif tag in SUBRESOURCE_TAGS:
            if a.get("src"):
                self.subresources.append((tag, a["src"]))

    def handle_startendtag(self, tag, attrs):
        self.handle_starttag(tag, attrs)

    def handle_data(self, data):
        if self._tag in ("script", "style"):
            if self._buf is not None:
                self._buf.append(data)
            return
        self.text.append(data)
        if self._buf is not None:
            self._buf.append(data)

    def handle_endtag(self, tag):
        if tag != self._tag:
            return
        text = "".join(self._buf or [])
        if tag == "title":
            self.title.append(text)
        elif tag in HEADINGS:
            self.headings.append((int(tag[1]), text))
        elif tag == "script" and self._script is not None:
            self._script["text"] = text
            if self._script["type"] == "application/ld+json":
                self.jsonld_raw.append(text)
            self.scripts.append(self._script)
            self._script = None
        self._tag, self._buf = None, None

    # -- helpers ---------------------------------------------------------
    def meta(self, key, attr="name"):
        for m in self.metas:
            if (m.get(attr) or "").strip().lower() == key:
                return m.get("content")
        return None

    def canonical(self):
        found = [href for rel, href in self.links if "canonical" in rel and href]
        return found

    def visible_text(self):
        return " ".join(self.text)


def read_page(path):
    with open(path, "rb") as fh:
        raw = fh.read()
    parser = PageParser()
    parser.feed(raw.decode("utf-8", "replace"))
    parser.close()
    return parser


def jsonld_types(value, out):
    """Collect every @type value in a parsed JSON-LD document."""
    if isinstance(value, dict):
        t = value.get("@type")
        if isinstance(t, str):
            out.add(t)
        elif isinstance(t, list):
            for item in t:
                if isinstance(item, str):
                    out.add(item)
        for v in value.values():
            jsonld_types(v, out)
    elif isinstance(value, list):
        for item in value:
            jsonld_types(item, out)


def is_absolute(url):
    parts = urlsplit(url)
    return bool(parts.scheme and parts.netloc)


def origin_of(url):
    parts = urlsplit(url)
    if not (parts.scheme and parts.netloc):
        return None
    return "%s://%s" % (parts.scheme.lower(), parts.netloc.lower())


def same_origin(url, origin):
    if url.startswith("//"):
        return False
    if not is_absolute(url):
        return True
    return origin_of(url) == origin


def resolve_target(dist, page_rel, href):
    """Return (list of candidate files, fragment) for an internal href, or (None, fragment) when external."""
    parts = urlsplit(href)
    if parts.scheme or parts.netloc:
        return None, parts.fragment
    frag = parts.fragment
    path = unquote(parts.path)
    if path == "":
        base = os.path.dirname(page_rel)
        return [os.path.join(dist, base, "index.html")], frag
    if path.startswith("/"):
        rel = path.lstrip("/")
    else:
        rel = os.path.normpath(os.path.join(os.path.dirname(page_rel), path)).replace(os.sep, "/")
        if rel.startswith(".."):
            return [], frag
    cands = []
    if rel.endswith("/") or rel == "":
        cands.append(os.path.join(dist, rel, "index.html"))
    elif os.path.splitext(rel)[1]:
        cands.append(os.path.join(dist, rel))
    else:
        cands.append(os.path.join(dist, rel, "index.html"))
        cands.append(os.path.join(dist, rel + ".html"))
        cands.append(os.path.join(dist, rel))
    return cands, frag


def audit(dist, site_url=None):
    """Return a report dict for the build output in `dist`."""
    if not os.path.isdir(dist):
        raise OSError("dist directory does not exist: %s" % dist)
    html_files = []
    for dirpath, dirnames, filenames in os.walk(dist):
        dirnames.sort()
        for name in sorted(filenames):
            if name.endswith(".html"):
                rel = os.path.relpath(os.path.join(dirpath, name), dist).replace(os.sep, "/")
                html_files.append(rel)
    html_files.sort()
    if not html_files:
        raise OSError("no HTML page found under %s" % dist)

    pages = {rel: read_page(os.path.join(dist, rel)) for rel in html_files}

    def url_path(rel):
        if rel == "index.html":
            return "/"
        if rel.endswith("/index.html"):
            return "/" + rel[: -len("index.html")]
        return "/" + rel

    findings = []      # (group, where, message)
    page_fail = {}     # rel -> set of groups with a finding

    def note(group, rel, message):
        findings.append((group, rel, message))
        page_fail.setdefault(rel, set()).add(group)

    # site origin: --site-url when given, else the origin of the first canonical found
    origin = None
    if site_url:
        origin = origin_of(site_url)
        if not origin:
            raise OSError("--site-url must be an absolute URL, got %r" % site_url)
    else:
        for rel in html_files:
            for href in pages[rel].canonical():
                if is_absolute(href):
                    origin = origin_of(href)
                    break
            if origin:
                break
    if not origin:
        origin = "https://example.invalid"

    canonicals = {}
    for rel in html_files:
        page = pages[rel]
        path = url_path(rel)
        kind, required_types = page_kind(path)

        # title
        titles = [t.strip() for t in page.title if t.strip()]
        if len(titles) != 1:
            note("title", rel, "expected exactly one non-empty <title>, found %d" % len(titles))
        elif len(titles[0]) > 70:
            note("title_len", rel, "title is %d characters (at most 70)" % len(titles[0]))

        # description
        desc = page.meta("description")
        if not desc or not desc.strip():
            note("description", rel, "missing or empty <meta name=\"description\">")
        elif len(desc.strip()) > 160:
            note("desc_len", rel, "description is %d characters (at most 160)" % len(desc.strip()))

        # canonical
        canon = page.canonical()
        if len(canon) != 1:
            note("canonical", rel, "expected exactly one <link rel=\"canonical\">, found %d" % len(canon))
        else:
            href = canon[0]
            if not is_absolute(href):
                note("canonical", rel, "canonical is not an absolute URL: %s" % href)
            else:
                if origin_of(href) != origin:
                    note("canonical", rel, "canonical origin %s is not the site origin %s" % (origin_of(href), origin))
                cpath = urlsplit(href).path or "/"
                if cpath != path:
                    note("canonical", rel, "canonical path %s does not point at this page (%s)" % (cpath, path))
                else:
                    canonicals[rel] = href.split("#")[0].split("?")[0]

        # JSON-LD
        types = set()
        if not page.jsonld_raw:
            note("jsonld", rel, "no <script type=\"application/ld+json\"> block")
        for raw in page.jsonld_raw:
            try:
                doc = json.loads(raw)
            except ValueError as err:
                note("jsonld", rel, "JSON-LD does not parse: %s" % err)
                continue
            jsonld_types(doc, types)
        missing = [t for t in required_types if t not in types]
        if missing:
            note("jsonld", rel, "page kind %s needs JSON-LD @type %s; found %s"
                 % (kind, ", ".join(missing), ", ".join(sorted(types)) or "none"))

        # OpenGraph
        for prop in ("og:title", "og:description", "og:type", "og:url", "og:image"):
            value = page.meta(prop, attr="property")
            if not value or not value.strip():
                note("opengraph", rel, "missing or empty <meta property=\"%s\">" % prop)
            elif prop == "og:image" and not same_origin(value.strip(), origin):
                note("opengraph", rel, "og:image is not same-origin: %s" % value.strip())

        # headings
        heads = [(lvl, txt.strip()) for lvl, txt in page.headings]
        h1s = [h for h in heads if h[0] == 1]
        if len(h1s) != 1:
            note("headings", rel, "expected exactly one <h1>, found %d" % len(h1s))
        if any(not txt for _lvl, txt in heads):
            note("headings", rel, "an empty heading element")
        if heads and heads[0][0] != 1:
            note("headings", rel, "the first heading is <h%d>, not <h1>" % heads[0][0])
        prev = 1
        for lvl, _txt in heads:
            if lvl > prev + 1:
                note("headings", rel, "heading level jumps from <h%d> to <h%d>" % (prev, lvl))
                break
            prev = lvl

        # lang
        if not page.lang or not LANG_RE.match(page.lang.strip()):
            note("lang", rel, "<html> has no valid lang attribute (%r)" % page.lang)

        # banner
        if BANNER not in page.visible_text():
            note("banner", rel, "the maturity banner is not shown verbatim")

        # noindex
        for name in ("robots", "googlebot"):
            content = (page.meta(name) or "").lower()
            if "noindex" in content:
                note("noindex", rel, "<meta name=\"%s\"> asks for noindex" % name)

        # img alt
        for img in page.imgs:
            if img["alt"] is None:
                note("img_alt", rel, "an <img> has no alt attribute (%s)" % (img["src"] or "no src"))

        # third party subresources and inline scripts
        for tag, url in page.subresources:
            if not same_origin(url, origin):
                note("third_party", rel, "<%s> loads another origin: %s" % (tag, url))
        for script in page.scripts:
            if script["type"] in ("application/ld+json", "application/json"):
                continue
            text = script["text"] or ""
            low = text.lower()
            for token in TRACKING_TOKENS:
                if token in low:
                    note("third_party", rel, "an inline script mentions a tracking token (%s)" % token)
                    break
            for needle in ("document.cookie", "navigator.sendbeacon"):
                if needle in low:
                    note("third_party", rel, "an inline script uses %s" % needle)
            if re.search(r"https?://", text):
                note("third_party", rel, "an inline script holds an absolute http(s) URL")

    # links (needs every page parsed)
    broken = 0
    for rel in html_files:
        page = pages[rel]
        for href in page.anchors:
            cands, frag = resolve_target(dist, rel, href)
            if cands is None:
                continue  # external or non-navigational scheme
            target = None
            for cand in cands:
                if os.path.isfile(cand):
                    target = cand
                    break
            if target is None:
                broken += 1
                note("links", rel, "internal link does not resolve: %s" % href)
                continue
            if frag:
                trel = os.path.relpath(target, dist).replace(os.sep, "/")
                if trel.endswith(".html"):
                    if frag not in pages[trel].ids:
                        broken += 1
                        note("links", rel, "anchor #%s is not in %s" % (frag, trel))

    # sitemap
    sitemap_path = os.path.join(dist, "sitemap.xml")
    if not os.path.isfile(sitemap_path):
        findings.append(("sitemap", "sitemap.xml", "sitemap.xml is missing"))
        page_fail.setdefault("sitemap.xml", set()).add("sitemap")
    else:
        try:
            root = ET.parse(sitemap_path).getroot()
        except ET.ParseError as err:
            findings.append(("sitemap", "sitemap.xml", "sitemap.xml does not parse: %s" % err))
            page_fail.setdefault("sitemap.xml", set()).add("sitemap")
        else:
            locs = []
            for elem in root.iter():
                if elem.tag.endswith("}loc") or elem.tag == "loc":
                    locs.append((elem.text or "").strip())
            for loc in locs:
                if not is_absolute(loc) or origin_of(loc) != origin:
                    findings.append(("sitemap", "sitemap.xml", "<loc> is not an absolute same-origin URL: %s" % loc))
                    page_fail.setdefault("sitemap.xml", set()).add("sitemap")
            want = set(canonicals.values())
            have = set(locs)
            for missing in sorted(want - have):
                findings.append(("sitemap", "sitemap.xml", "page not listed: %s" % missing))
                page_fail.setdefault("sitemap.xml", set()).add("sitemap")
            for extra in sorted(have - want):
                findings.append(("sitemap", "sitemap.xml", "listed page is not built: %s" % extra))
                page_fail.setdefault("sitemap.xml", set()).add("sitemap")
            if len(locs) != len(have):
                findings.append(("sitemap", "sitemap.xml", "a page is listed more than once"))
                page_fail.setdefault("sitemap.xml", set()).add("sitemap")

    # robots.txt
    robots_path = os.path.join(dist, "robots.txt")
    if not os.path.isfile(robots_path):
        findings.append(("robots", "robots.txt", "robots.txt is missing"))
        page_fail.setdefault("robots.txt", set()).add("robots")
    else:
        with open(robots_path, encoding="utf-8", errors="replace") as fh:
            robots = fh.read()
        lines = [ln.strip() for ln in robots.splitlines()]
        if not any(ln.lower().startswith("user-agent:") for ln in lines):
            findings.append(("robots", "robots.txt", "no User-agent line"))
            page_fail.setdefault("robots.txt", set()).add("robots")
        if any(re.match(r"(?i)^disallow:\s*/\s*$", ln) for ln in lines):
            findings.append(("robots", "robots.txt", "a blanket `Disallow: /` blocks every crawler"))
            page_fail.setdefault("robots.txt", set()).add("robots")
        sitemap_lines = [ln for ln in lines if ln.lower().startswith("sitemap:")]
        if not sitemap_lines:
            findings.append(("robots", "robots.txt", "no Sitemap line"))
            page_fail.setdefault("robots.txt", set()).add("robots")
        else:
            value = sitemap_lines[0].split(":", 1)[1].strip()
            if value != origin + "/sitemap.xml":
                findings.append(("robots", "robots.txt", "Sitemap line is %s, expected %s/sitemap.xml" % (value, origin)))
                page_fail.setdefault("robots.txt", set()).add("robots")

    # public_boundary (built HTML + llms*.txt must carry zero private backlog/governance/home-path/[object Object] leaks)
    boundary_targets = list(html_files)
    for extra_txt in ("llms.txt", "llms-full.txt"):
        if os.path.isfile(os.path.join(dist, extra_txt)):
            boundary_targets.append(extra_txt)
    boundary_where = []
    for rel in boundary_targets:
        with open(os.path.join(dist, rel), encoding="utf-8", errors="replace") as fh:
            raw_text = fh.read()
        for label, pattern in PUBLIC_BOUNDARY_RES:
            match = pattern.search(raw_text)
            if match:
                findings.append(("public_boundary", rel, "%s leak (%s)" % (label, match.group(0))))
                page_fail.setdefault("public_boundary", set()).add("public_boundary")
                boundary_where.append(rel)
                break

    # score
    earned = 0.0
    total = 0.0
    groups = {}
    site_key = {"sitemap": "sitemap.xml", "robots": "robots.txt", "public_boundary": "public_boundary"}
    for name, weight, required, per_page in CHECKS:
        if per_page:
            failed = [rel for rel in html_files if name in page_fail.get(rel, ())]
            total += weight * len(html_files)
            earned += weight * (len(html_files) - len(failed))
            groups[name] = {"weight": weight, "required": required, "checked": len(html_files),
                            "failed": len(failed), "where": sorted(failed)[:5]}
        else:
            failed = name in page_fail.get(site_key[name], ())
            total += weight
            earned += 0.0 if failed else weight
            groups[name] = {"weight": weight, "required": required, "checked": 1,
                            "failed": 1 if failed else 0,
                            "where": sorted(set(boundary_where))[:5] if name == "public_boundary" else []}
    score = 100.0 * earned / total if total else 0.0
    required_failed = sorted({g for g, _w, req, _pp in CHECKS if req and groups[g]["failed"]})
    passed = not required_failed and score >= THRESHOLD
    return {
        "dist": dist,
        "origin": origin,
        "pages": len(html_files),
        "score": score,
        "groups": groups,
        "findings": findings,
        "broken_links": broken,
        "required_failed": required_failed,
        "passed": passed,
    }


def print_report(report, limit=60):
    print("seo_audit: dist=%s pages=%d site=%s" % (report["dist"], report["pages"], report["origin"]))
    for name, _w, _req, _pp in CHECKS:
        g = report["groups"][name]
        state = "PASS" if g["failed"] == 0 else "FAIL"
        print("  %-13s %2d  %4d/%-4d %s" % (name, g["weight"], g["checked"] - g["failed"], g["checked"], state))
    if report["findings"]:
        print("findings (%d):" % len(report["findings"]))
        for group, where, message in report["findings"][:limit]:
            print("  %s: %s: %s" % (group, where, message))
        if len(report["findings"]) > limit:
            print("  ... %d more" % (len(report["findings"]) - limit))
    print("score: %.2f/100 (threshold %.2f) broken_links=%d" % (report["score"], THRESHOLD, report["broken_links"]))
    if report["passed"]:
        print("SEO: PASS")
    else:
        why = []
        if report["required_failed"]:
            why.append("required check(s) failed: " + ", ".join(report["required_failed"]))
        if report["score"] < THRESHOLD:
            why.append("score under the threshold")
        print("SEO: FAIL (%s)" % "; ".join(why))


# ---------------------------------------------------------------- self-test
GOOD_HEAD = """<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>{title}</title>
<meta name="description" content="{desc}">
<link rel="canonical" href="{canon}">
<meta property="og:title" content="{title}">
<meta property="og:description" content="{desc}">
<meta property="og:type" content="website">
<meta property="og:url" content="{canon}">
<meta property="og:image" content="{origin}/og-card.png">
<link rel="stylesheet" href="/styles.css">
<script type="application/ld+json">{jsonld}</script>
</head>
<body>
<p>{banner}</p>
<nav><a href="/">Home</a> <a href="/recipes/001-demo/">Recipe</a> <a href="/errors/E0101/">Error</a></nav>
<main id="main">
<h1>{title}</h1>
{body}
</main>
</body>
</html>
"""

HOME_LD = json.dumps({"@context": "https://schema.org", "@type": "SoftwareApplication", "name": "Caiman",
                      "programmingLanguage": {"@type": "ProgrammingLanguage", "name": "Caiman"}})
RECIPE_LD = json.dumps([{"@context": "https://schema.org", "@type": "HowTo", "name": "demo"},
                        {"@context": "https://schema.org", "@type": "SoftwareSourceCode", "programmingLanguage": "Caiman"}])
ERROR_LD = json.dumps({"@context": "https://schema.org", "@type": "TechArticle", "headline": "E0101"})


def build_good_site(root, origin):
    os.makedirs(os.path.join(root, "recipes", "001-demo"), exist_ok=True)
    os.makedirs(os.path.join(root, "errors", "E0101"), exist_ok=True)
    with open(os.path.join(root, "styles.css"), "w", encoding="utf-8") as fh:
        fh.write("body{color:#111}\n")
    with open(os.path.join(root, "og-card.png"), "wb") as fh:
        fh.write(b"\x89PNG\r\n\x1a\n")
    pages = [
        ("index.html", "Caiman (pre-alpha)", "A strict systems language.", origin + "/", HOME_LD,
         "<h2>Limits</h2><p>Pre-alpha.</p>"),
        ("recipes/001-demo/index.html", "Read a file line by line", "How to read a file.",
         origin + "/recipes/001-demo/", RECIPE_LD, "<h2>Program</h2><p>code</p><h3>Why</h3><p>safe</p>"),
        ("errors/E0101/index.html", "E0101 assignment through immutable value", "Compiler diagnostic E0101.",
         origin + "/errors/E0101/", ERROR_LD, "<h2>Message</h2><p>text</p>"),
    ]
    for rel, title, desc, canon, ld, body in pages:
        with open(os.path.join(root, rel), "w", encoding="utf-8") as fh:
            fh.write(GOOD_HEAD.format(title=title, desc=desc, canon=canon, jsonld=ld, body=body,
                                      origin=origin, banner=BANNER))
    with open(os.path.join(root, "sitemap.xml"), "w", encoding="utf-8") as fh:
        fh.write('<?xml version="1.0" encoding="UTF-8"?>\n'
                 '<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">\n'
                 + "".join("  <url><loc>%s</loc></url>\n" % c for _r, _t, _d, c, _l, _b in pages)
                 + "</urlset>\n")
    with open(os.path.join(root, "robots.txt"), "w", encoding="utf-8") as fh:
        fh.write("User-agent: *\nAllow: /\nSitemap: %s/sitemap.xml\n" % origin)


def self_test():
    origin = "https://example.invalid"
    failures = []

    def expect(label, cond, detail=""):
        if not cond:
            failures.append("%s %s" % (label, detail))

    def fresh(tmp, name):
        root = os.path.join(tmp, name)
        os.makedirs(root)
        build_good_site(root, origin)
        return root

    def edit(root, rel, old, new):
        path = os.path.join(root, rel)
        with open(path, encoding="utf-8") as fh:
            text = fh.read()
        if old not in text:
            failures.append("fixture edit did not apply to %s (%r)" % (rel, old))
            return
        with open(path, "w", encoding="utf-8") as fh:
            fh.write(text.replace(old, new, 1))

    with tempfile.TemporaryDirectory(prefix="seo_audit_selftest_") as tmp:
        good = fresh(tmp, "good")
        rep = audit(good, origin)
        expect("good site passes", rep["passed"] and abs(rep["score"] - 100.0) < 1e-9,
               "score=%s findings=%s" % (rep["score"], rep["findings"][:3]))
        expect("good site has 3 pages", rep["pages"] == 3, "pages=%d" % rep["pages"])

        def case(name, rel, old, new, group, required=True):
            root = fresh(tmp, name)
            edit(root, rel, old, new)
            r = audit(root, origin)
            expect(name + " fails the run", not r["passed"], "score=%.2f" % r["score"])
            expect(name + " reports " + group, group in r["groups"] and r["groups"][group]["failed"] > 0,
                   "groups=%s" % {k: v["failed"] for k, v in r["groups"].items() if v["failed"]})
            if required:
                expect(name + " is a required failure", group in r["required_failed"])

        case("no-title", "index.html", "<title>Caiman (pre-alpha)</title>", "", "title")
        case("no-description", "index.html",
             '<meta name="description" content="A strict systems language.">', "", "description")
        case("no-canonical", "index.html", '<link rel="canonical" href="%s/">' % origin, "", "canonical")
        case("canonical-elsewhere", "index.html", '<link rel="canonical" href="%s/">' % origin,
             '<link rel="canonical" href="%s/recipes/001-demo/">' % origin, "canonical")
        case("canonical-relative", "index.html", '<link rel="canonical" href="%s/">' % origin,
             '<link rel="canonical" href="/">', "canonical")
        case("bad-jsonld", "index.html", HOME_LD, '{"@type": "SoftwareApplication",}', "jsonld")
        case("wrong-jsonld-type", "recipes/001-demo/index.html", RECIPE_LD,
             json.dumps({"@context": "https://schema.org", "@type": "WebPage"}), "jsonld")
        case("no-jsonld", "errors/E0101/index.html", ERROR_LD, "", "jsonld")
        case("no-og-image", "index.html", '<meta property="og:image" content="%s/og-card.png">' % origin, "",
             "opengraph")
        case("remote-og-image", "index.html", '<meta property="og:image" content="%s/og-card.png">' % origin,
             '<meta property="og:image" content="https://cdn.invalid/card.png">', "opengraph")
        case("two-h1", "index.html", "<h1>Caiman (pre-alpha)</h1>", "<h1>Caiman (pre-alpha)</h1><h1>again</h1>",
             "headings")
        case("heading-jump", "index.html", "<h2>Limits</h2>", "<h3>Limits</h3>", "headings")
        case("first-heading-h2", "index.html", "<h1>Caiman (pre-alpha)</h1>\n<h2>Limits</h2>", "<h2>Limits</h2>",
             "headings")
        case("no-lang", "index.html", '<html lang="en">', "<html>", "lang")
        case("broken-link", "index.html", '<a href="/recipes/001-demo/">Recipe</a>',
             '<a href="/recipes/404/">Recipe</a>', "links")
        case("broken-anchor", "index.html", '<a href="/recipes/001-demo/">Recipe</a>',
             '<a href="/recipes/001-demo/#nope">Recipe</a>', "links")
        case("third-party-script", "index.html", "</head>",
             '<script src="https://cdn.invalid/x.js"></script></head>', "third_party")
        case("inline-tracker", "index.html", "</head>", "<script>var analytics=1;</script></head>", "third_party")
        case("cookie-script", "index.html", "</head>", "<script>document.cookie='a=b';</script></head>",
             "third_party")
        case("no-banner", "index.html", BANNER, "Pre-alpha", "banner")

        # advisory checks: the run still passes, the score drops below 100
        root = fresh(tmp, "advisory-noindex")
        edit(root, "index.html", "</head>", '<meta name="robots" content="noindex"></head>')
        r = audit(root, origin)
        expect("noindex is advisory", r["passed"] and r["score"] < 100.0, "score=%.2f passed=%s" % (r["score"], r["passed"]))
        root = fresh(tmp, "advisory-alt")
        edit(root, "index.html", "<h2>Limits</h2>", '<img src="/og-card.png"><h2>Limits</h2>')
        r = audit(root, origin)
        expect("missing alt is advisory", r["passed"] and r["score"] < 100.0, "score=%.2f" % r["score"])
        root = fresh(tmp, "advisory-long-title")
        edit(root, "index.html", "<title>Caiman (pre-alpha)</title>",
             "<title>" + "x" * 80 + "</title>")
        r = audit(root, origin)
        expect("long title is advisory", r["passed"] and r["score"] < 100.0, "score=%.2f" % r["score"])

        # site checks
        root = fresh(tmp, "sitemap-missing-page")
        edit(root, "sitemap.xml", "  <url><loc>%s/errors/E0101/</loc></url>\n" % origin, "")
        r = audit(root, origin)
        expect("sitemap gap fails", not r["passed"] and "sitemap" in r["required_failed"])
        root = fresh(tmp, "sitemap-extra")
        edit(root, "sitemap.xml", "</urlset>", "  <url><loc>%s/ghost/</loc></url>\n</urlset>" % origin)
        r = audit(root, origin)
        expect("sitemap extra fails", not r["passed"] and "sitemap" in r["required_failed"])
        root = fresh(tmp, "no-robots")
        os.remove(os.path.join(root, "robots.txt"))
        r = audit(root, origin)
        expect("missing robots.txt fails", not r["passed"] and "robots" in r["required_failed"])
        root = fresh(tmp, "robots-disallow")
        edit(root, "robots.txt", "Allow: /", "Disallow: /")
        r = audit(root, origin)
        expect("blanket disallow fails", not r["passed"] and "robots" in r["required_failed"])
        root = fresh(tmp, "public-boundary-leak")
        edit(root, "index.html", "<p>Pre-alpha.</p>", "<p>Tracked in " + "B-" + "2341" + " [object Object].</p>")
        r = audit(root, origin)
        expect("public boundary leak fails", not r["passed"] and "public_boundary" in r["required_failed"])

        # an empty or missing dist is an error, never a pass
        empty = os.path.join(tmp, "empty")
        os.makedirs(empty)
        try:
            audit(empty, origin)
            failures.append("an empty dist was audited without an error")
        except OSError:
            pass
        try:
            audit(os.path.join(tmp, "nope"), origin)
            failures.append("a missing dist was audited without an error")
        except OSError:
            pass

        # the two gates are independent: an advisory finding on one page still passes, and the same finding
        # on every page of a tiny site drops the score under the threshold without failing a required check
        root = fresh(tmp, "threshold")
        for rel in ("index.html", "recipes/001-demo/index.html", "errors/E0101/index.html"):
            edit(root, rel, "</head>", '<meta name="robots" content="noindex"></head>')
        r = audit(root, origin)
        expect("advisory findings on every page fail on score alone",
               (not r["passed"]) and not r["required_failed"] and r["score"] < THRESHOLD,
               "score=%.2f required=%s" % (r["score"], r["required_failed"]))
        root = fresh(tmp, "threshold-one-page")
        edit(root, "index.html", "</head>", '<meta name="robots" content="noindex"></head>')
        r = audit(root, origin)
        expect("an advisory finding on one page still passes",
               r["passed"] and not r["required_failed"] and r["score"] < 100.0,
               "score=%.2f" % r["score"])

    if failures:
        for f in failures:
            print("FAIL:", f)
        print("SEO SELF-TEST: FAIL (%d case(s))" % len(failures))
        return 1
    print("SEO SELF-TEST: PASS (good site passes; every seeded defect is reported)")
    return 0


def main(argv=None):
    rubric = ""
    if __doc__ and "RUBRIC (fixed" in __doc__:
        rubric = "RUBRIC (fixed" + __doc__.split("RUBRIC (fixed", 1)[1]
    ap = argparse.ArgumentParser(
        prog="seo_audit.py",
        description="Static SEO and accessibility audit of the built documentation portal (no network).",
        epilog=rubric or None,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    ap.add_argument("--dist", metavar="DIR", help="the built site (for example website/dist)")
    ap.add_argument("--site-url", metavar="URL", help="canonical site origin (default: the first canonical found)")
    ap.add_argument("--self-test", action="store_true", help="build good and bad fixtures and assert the verdicts")
    args = ap.parse_args(argv)

    if args.self_test:
        return self_test()
    if not args.dist:
        ap.error("--dist DIR or --self-test is required")
    try:
        report = audit(args.dist, args.site_url)
    except OSError as err:
        print("seo_audit: %s" % err, file=sys.stderr)
        return 2
    print_report(report)
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
