#!/usr/bin/env python3
"""Build a compact reading list and a self-contained Caiman reference."""

import argparse
from pathlib import Path

from check_recipes import RECIPE_RE, SECTIONS, SECTION_MARKERS, parse_recipe

ROOT = Path(__file__).resolve().parents[1]
DOCS = ROOT / "docs"


def std_index():
    """Index import paths directly from the SDK, independent of the host compiler."""
    packages = []
    for manifest in sorted((ROOT / "std").rglob("caiman.toml")):
        folder = manifest.parent
        modules = sorted(path.stem for path in folder.glob("*.cm"))
        if modules:
            name = folder.relative_to(ROOT).as_posix()
            rel_pkg = "std" if folder == ROOT / "std" else folder.relative_to(ROOT / "std").as_posix()
            packages.append(f"- [{name}](/std/{rel_pkg}/) — " + ", ".join(modules))
    if not packages:
        raise ValueError("empty standard library")
    return "## Standard library modules by package\n\n" + "\n".join(packages)


def generate():
    summary = [
        "# Caiman",
        "> Caiman compiles to C11. Check programs with `caiman check` and run "
        "their tests with `caiman test --engine both`.",
        "## Getting started",
        "- [Install the SDK](/install/)\n"
        "- [Build and test a service](/quickstart/)\n"
        "- [Authoring guide, standard library and complete recipes](/llms-full.txt)",
        std_index(),
        "## Recipes",
    ]
    links = []
    recipes = []
    for path in sorted((DOCS / "recipes").iterdir()):
        if not RECIPE_RE.fullmatch(path.name):
            continue
        text = path.read_text(encoding="utf-8")
        recipe, errors = parse_recipe(text)
        if recipe["sections"] != SECTIONS:
            errors.append("missing or out-of-order recipe sections")
        for section, markers in SECTION_MARKERS.items():
            blocks = recipe["blocks"].get(section, [])
            if [block[0] for block in blocks] != markers:
                errors.append(f"incomplete {section} section")
        if errors:
            raise ValueError(f"{path.name}: {errors}")
        number, _slug = path.stem.split("-", 1)
        links.append(f"- [{number} · {recipe['title']}](/recipes/{path.stem}/)")
        recipes.append(text.rstrip())
    if not recipes:
        raise ValueError("empty recipe catalog")
    summary.append("\n".join(links))
    full = summary + [
        (DOCS / filename).read_text(encoding="utf-8").rstrip()
        for filename in ("CAIMAN_AUTHOR_SKILL.md", "QUICKSTART_30MIN.md")
    ] + recipes
    return {"llms.txt": summary, "llms-full.txt": full}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out-dir", type=Path, required=True)
    out = parser.parse_args().out_dir
    out.mkdir(parents=True, exist_ok=True)
    for filename, sections in generate().items():
        (out / filename).write_bytes(("\n\n".join(sections) + "\n").encode("utf-8"))


if __name__ == "__main__":
    main()
