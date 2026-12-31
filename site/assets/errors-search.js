/*
 * Copyright 2026 Caiman contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * Caiman Error & Typing Explorer — instant offline client-side search over
 * window.CAIMAN_INDEX.diagnostics and window.CAIMAN_INDEX.advise_rules.
 */
(function (root, factory) {
  "use strict";
  if (typeof module === "object" && module.exports) {
    module.exports = factory();
  } else {
    root.CaimanErrorsSearch = factory();
  }
})(typeof globalThis !== "undefined" ? globalThis : window, function () {
  "use strict";

  var PREFERRED_FAMILIES = [
    "Ownership",
    "Regions/Arenas",
    "Effects",
    "Types/Patterns",
    "Traits/Registries",
    "Packages/Context",
    "Visibility/FFI",
    "Send/Isolation",
    "Result/Errors",
    "Size/Tailcall"
  ];

  var KIND_ORDER = {
    error: 0,
    warning: 1,
    hint: 2,
    advise: 3
  };

  function safeStr(val) {
    return val == null ? "" : String(val);
  }

  function escapeHtml(text) {
    return safeStr(text)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  function normalizeItems(index) {
    var idx = index || {};
    var diags = Array.isArray(idx.diagnostics) ? idx.diagnostics : [];
    var advise = Array.isArray(idx.advise_rules) ? idx.advise_rules : [];
    var recipes = Array.isArray(idx.recipes) ? idx.recipes : [];
    var recipeMap = {};
    var items = [];
    var i;

    for (i = 0; i < recipes.length; i++) {
      if (recipes[i] && recipes[i].id) {
        recipeMap[recipes[i].id] = recipes[i];
      }
    }

    for (i = 0; i < diags.length; i++) {
      var d = diags[i];
      var rules = Array.isArray(d.rules) ? d.rules.slice() : [];
      var recipeIds = Array.isArray(d.recipe_ids) ? d.recipe_ids.slice() : [];
      var jsonStr = "";
      try {
        jsonStr = d.diagnostic_json_example
          ? JSON.stringify(d.diagnostic_json_example, null, 2)
          : "";
      } catch (_) {
        jsonStr = "";
      }
      var item = {
        id: safeStr(d.code),
        code: safeStr(d.code),
        itemType: "diagnostic",
        kind: safeStr(d.kind || d.severity || "error").toLowerCase(),
        severity: safeStr(d.severity || d.kind || "error").toLowerCase(),
        family: safeStr(d.family || "Other"),
        rules: rules,
        recipe_ids: recipeIds,
        title: safeStr(d.title),
        summary: safeStr(d.summary),
        plain_explanation: safeStr(d.plain_explanation),
        failing_snippet: safeStr(d.failing_snippet),
        fixed_snippet: safeStr(d.fixed_snippet),
        diagnostic_json_example: d.diagnostic_json_example || null,
        diagnostic_json_pretty: jsonStr,
        reserved: Boolean(d.reserved),
        source_ref: safeStr(d.source_ref),
        directive: "",
        what: "",
        fix: "",
        cli_flag: ""
      };
      enrichSearchFields(item, recipeMap);
      items.push(item);
    }

    for (i = 0; i < advise.length; i++) {
      var a = advise[i];
      var adviseItem = {
        id: safeStr(a.id),
        code: safeStr(a.id),
        itemType: "advise",
        kind: "advise",
        severity: "advise",
        family: "Advise",
        rules: a.cli_flag ? [safeStr(a.cli_flag)] : ["--advise"],
        recipe_ids: [],
        title: safeStr(a.id),
        summary: safeStr(a.what) + (a.fix ? " Fix: " + safeStr(a.fix) : ""),
        plain_explanation: safeStr(a.plain_explanation),
        failing_snippet: safeStr(a.failing_snippet),
        fixed_snippet: safeStr(a.fixed_snippet),
        diagnostic_json_example: null,
        diagnostic_json_pretty: "",
        reserved: false,
        source_ref: safeStr(a.source_ref),
        directive: safeStr(a.directive),
        what: safeStr(a.what),
        fix: safeStr(a.fix),
        cli_flag: safeStr(a.cli_flag || "--advise")
      };
      enrichSearchFields(adviseItem, recipeMap);
      items.push(adviseItem);
    }

    items.sort(compareDefaultOrder);
    return items;
  }

  function enrichSearchFields(item, recipeMap) {
    item._codeLower = item.code.toLowerCase();
    item._familyLower = item.family.toLowerCase();
    item._titleLower = item.title.toLowerCase();
    item._summaryLower = item.summary.toLowerCase();
    item._plainLower = item.plain_explanation.toLowerCase();
    item._rulesLower = item.rules.map(function (r) {
      return r.toLowerCase();
    });
    item._rulesJoined = item._rulesLower.join(" ");
    var recipeTerms = [];
    if (Array.isArray(item.recipe_ids)) {
      for (var i = 0; i < item.recipe_ids.length; i++) {
        var rid = item.recipe_ids[i];
        recipeTerms.push(safeStr(rid).toLowerCase());
        var rec = recipeMap && recipeMap[rid];
        if (rec) {
          recipeTerms.push(safeStr(rec.title).toLowerCase());
        }
      }
    }
    item._recipesJoined = recipeTerms.join(" ");
    item._snippetsLower = (
      item.failing_snippet +
      "\n" +
      item.fixed_snippet +
      "\n" +
      item.directive +
      "\n" +
      item.what +
      "\n" +
      item.fix
    ).toLowerCase();
    item._allLower = [
      item._codeLower,
      item._rulesJoined,
      item._familyLower,
      item.kind,
      item._titleLower,
      item._summaryLower,
      item._plainLower,
      item._recipesJoined,
      item._snippetsLower
    ].join(" ");
  }

  function compareDefaultOrder(a, b) {
    var ka = KIND_ORDER.hasOwnProperty(a.kind) ? KIND_ORDER[a.kind] : 9;
    var kb = KIND_ORDER.hasOwnProperty(b.kind) ? KIND_ORDER[b.kind] : 9;
    if (ka !== kb) return ka - kb;
    return a.code < b.code ? -1 : a.code > b.code ? 1 : 0;
  }

  function collectFamilies(index) {
    var diags = index && Array.isArray(index.diagnostics) ? index.diagnostics : [];
    var present = {};
    var i;
    for (i = 0; i < diags.length; i++) {
      var fam = safeStr(diags[i].family);
      if (fam) {
        present[fam] = (present[fam] || 0) + 1;
      }
    }

    var result = [];
    var added = {};
    for (i = 0; i < PREFERRED_FAMILIES.length; i++) {
      var pf = PREFERRED_FAMILIES[i];
      if (present[pf]) {
        result.push({ name: pf, count: present[pf] });
        added[pf] = true;
      }
    }

    var extra = Object.keys(present).filter(function (k) {
      return !added[k];
    });
    extra.sort();
    for (i = 0; i < extra.length; i++) {
      result.push({ name: extra[i], count: present[extra[i]] });
    }
    return result;
  }

  function stripWildcardEdges(str) {
    var s = safeStr(str);
    var start = 0;
    var end = s.length;
    while (start < end && s.charAt(start) === "*") start++;
    while (end > start && s.charAt(end - 1) === "*") end--;
    return s.slice(start, end);
  }

  function matchToken(haystack, tok) {
    if (!tok) return true;
    if (tok.indexOf("*") === -1) {
      return haystack.indexOf(tok) !== -1;
    }
    var parts = tok.split("*");
    var pos = 0;
    for (var i = 0; i < parts.length; i++) {
      var part = parts[i];
      if (!part) continue;
      var found = haystack.indexOf(part, pos);
      if (found === -1) return false;
      pos = found + part.length;
    }
    return true;
  }

  function scoreItem(item, queryTrimmed, queryLower, tokens) {
    if (!queryLower) return 1;

    // 1. Exact code / ID match
    if (item._codeLower === queryLower) return 1000;

    // 2. Code prefix match (e.g. "E01", "E01*", "W16", "manual")
    if (item._codeLower.indexOf(queryLower) === 0) return 860;

    // 3. Exact rule ID match (e.g. "R-OWN-2")
    var i;
    for (i = 0; i < item._rulesLower.length; i++) {
      if (item._rulesLower[i] === queryLower) return 820;
    }

    // 4. Rule ID prefix match (e.g. "R-OWN-", "R-OWN-*", "R-REG-*", "R-EFF-*")
    for (i = 0; i < item._rulesLower.length; i++) {
      if (item._rulesLower[i].indexOf(queryLower) === 0) return 760;
    }

    // 5. Rule substring match
    if (item._rulesJoined.indexOf(queryLower) !== -1) return 700;

    // 6. Exact phrase match in title / family / plain explanation / summary
    if (item._titleLower === queryLower) return 680;
    if (item._titleLower.indexOf(queryLower) === 0) return 640;
    if (item._titleLower.indexOf(queryLower) !== -1) return 600;
    if (item._familyLower.indexOf(queryLower) !== -1) return 560;
    if (item._plainLower.indexOf(queryLower) !== -1) return 520;
    if (item._summaryLower.indexOf(queryLower) !== -1) return 500;

    // 7. Multi-token (and optional interior '*' glob) match across all fields
    if (tokens.length === 0) return 0;
    var score = 0;
    for (i = 0; i < tokens.length; i++) {
      var tok = tokens[i];
      if (matchToken(item._codeLower, tok)) {
        score += 120;
      } else if (matchToken(item._rulesJoined, tok)) {
        score += 100;
      } else if (matchToken(item._titleLower, tok)) {
        score += 85;
      } else if (matchToken(item._familyLower, tok)) {
        score += 70;
      } else if (matchToken(item._plainLower, tok)) {
        score += 55;
      } else if (matchToken(item._summaryLower, tok)) {
        score += 45;
      } else if (item._recipesJoined && matchToken(item._recipesJoined, tok)) {
        score += 35;
      } else if (matchToken(item._snippetsLower, tok)) {
        score += 25;
      } else {
        return 0;
      }
    }

    // Slight boost if reserved == false so active errors rank above reserved placeholders
    if (!item.reserved && queryTrimmed.length > 0) {
      score += 5;
    }
    return score;
  }

  function searchItems(items, opts) {
    var options = opts || {};
    var queryTrimmed = safeStr(options.q).trim();
    var queryLower = stripWildcardEdges(queryTrimmed.toLowerCase());
    var family = safeStr(options.family || "All");
    var kind = safeStr(options.kind || "all").toLowerCase();

    var tokens = queryTrimmed
      ? queryTrimmed
          .toLowerCase()
          .split(/\s+/)
          .map(stripWildcardEdges)
          .filter(Boolean)
      : [];

    var scored = [];
    for (var i = 0; i < items.length; i++) {
      var item = items[i];
      if (kind !== "all" && item.kind !== kind) continue;
      if (family !== "All" && family !== "" && item.family !== family) continue;

      var s = scoreItem(item, queryTrimmed, queryLower, tokens);
      if (s > 0) {
        scored.push({ item: item, score: s });
      }
    }

    if (queryLower) {
      scored.sort(function (a, b) {
        if (b.score !== a.score) return b.score - a.score;
        return compareDefaultOrder(a.item, b.item);
      });
    }

    return scored.map(function (entry) {
      return entry.item;
    });
  }

  function formatAiFixContext(item) {
    if (!item) return "";
    var lines = [];
    var rulesStr = item.rules && item.rules.length ? item.rules.join(", ") : "none";

    if (item.itemType === "advise") {
      lines.push("## [" + item.code + "] --advise rule");
      lines.push("- Severity: advise (--advise)");
      lines.push("- Family: " + item.family);
      lines.push("- Rule: " + rulesStr);
      lines.push("- Directive: " + item.directive);
      lines.push("- Source: " + item.source_ref);
      lines.push("");
      lines.push("### Canonical Spec Summary");
      lines.push("What: " + item.what);
      lines.push("Fix: " + item.fix);
      lines.push("");
      lines.push("### Plain Explanation");
      lines.push(item.plain_explanation);
      lines.push("");
      lines.push("### Failing Example (.cm)");
      lines.push("```caiman");
      lines.push(item.failing_snippet);
      lines.push("```");
      lines.push("");
      lines.push("### Fixed Example (.cm)");
      lines.push("```caiman");
      lines.push(item.fixed_snippet);
      lines.push("```");
      lines.push("");
      lines.push("### Suppression Directive");
      lines.push("```caiman");
      lines.push(item.directive);
      lines.push("```");
      return lines.join("\n");
    }

    lines.push("## [" + item.code + "] " + item.title);
    lines.push("- Severity: " + item.severity + " (" + item.kind + ")");
    lines.push("- Family: " + item.family);
    lines.push("- Rule: " + rulesStr);
    lines.push("- Reserved: " + (item.reserved ? "yes" : "no"));
    lines.push("- Source: " + item.source_ref);
    lines.push("");
    lines.push("### Canonical Spec Summary");
    lines.push(item.summary);
    lines.push("");
    lines.push("### Plain Explanation");
    lines.push(item.plain_explanation);
    lines.push("");
    lines.push("### Failing Example (.cm)");
    lines.push("```caiman");
    lines.push(item.failing_snippet);
    lines.push("```");
    lines.push("");
    lines.push("### Fixed Example (.cm)");
    lines.push("```caiman");
    lines.push(item.fixed_snippet);
    lines.push("```");
    lines.push("");
    lines.push("### Schema-1 JSON (`caiman-proto --diagnostics=json`)");
    lines.push("```json");
    lines.push(item.diagnostic_json_pretty || "{}");
    lines.push("```");
    return lines.join("\n");
  }

  function parseHashState(hashStr) {
    var raw = safeStr(hashStr);
    if (raw.charAt(0) === "#") raw = raw.slice(1);
    var state = { q: "", family: "All", kind: "all", code: "" };
    if (!raw) return state;

    var parts = raw.split("&");
    for (var i = 0; i < parts.length; i++) {
      var part = parts[i];
      if (!part) continue;
      var eq = part.indexOf("=");
      var key = eq === -1 ? part : part.slice(0, eq);
      var val = eq === -1 ? "" : part.slice(eq + 1);
      try {
        key = decodeURIComponent(key);
        val = decodeURIComponent(val.replace(/\+/g, " "));
      } catch (_) {
        // Keep raw if malformed percent-encoding
      }
      if (key === "q") state.q = val;
      else if (key === "family" && val) state.family = val;
      else if (key === "kind" && val) state.kind = val.toLowerCase();
      else if (key === "code" && val) state.code = val;
    }
    return state;
  }

  function serializeHashState(state) {
    var params = [];
    if (state.q) params.push("q=" + encodeURIComponent(state.q));
    if (state.family && state.family !== "All") {
      params.push("family=" + encodeURIComponent(state.family));
    }
    if (state.kind && state.kind !== "all") {
      params.push("kind=" + encodeURIComponent(state.kind));
    }
    if (state.code) params.push("code=" + encodeURIComponent(state.code));
    return params.length ? "#" + params.join("&") : "";
  }

  function badgeClassForKind(kind) {
    if (kind === "error") return "badge--error";
    if (kind === "warning") return "badge--warning";
    if (kind === "hint") return "badge--hint";
    if (kind === "advise") return "badge--advise";
    return "";
  }

  function copyTextToClipboard(text, btn) {
    function markCopied() {
      if (!btn) return;
      var orig = btn.getAttribute("data-orig-label") || btn.textContent;
      btn.setAttribute("data-orig-label", orig);
      btn.textContent = "Copied";
      btn.setAttribute("data-copied", "true");
      if (btn._copyTimer) {
        clearTimeout(btn._copyTimer);
      }
      btn._copyTimer = setTimeout(function () {
        btn.textContent = orig;
        btn.removeAttribute("data-copied");
        btn._copyTimer = null;
      }, 1400);
    }

    function fallbackCopy() {
      var ta = document.createElement("textarea");
      ta.value = text;
      ta.setAttribute("readonly", "");
      ta.style.position = "fixed";
      ta.style.left = "-9999px";
      document.body.appendChild(ta);
      ta.select();
      try {
        document.execCommand("copy");
        markCopied();
      } finally {
        document.body.removeChild(ta);
      }
    }

    if (
      typeof navigator !== "undefined" &&
      navigator.clipboard &&
      navigator.clipboard.writeText
    ) {
      navigator.clipboard.writeText(text).then(markCopied, fallbackCopy);
    } else {
      fallbackCopy();
    }
  }

  function initBrowser() {
    if (typeof document === "undefined" || typeof window === "undefined") return;
    var index = window.CAIMAN_INDEX;
    if (!index) return;

    var searchInput = document.getElementById("err-search-input");
    var clearBtn = document.getElementById("err-clear-btn");
    var emptyResetBtn = document.getElementById("err-empty-reset");
    var kindContainer = document.getElementById("kind-filter-pills");
    var familyContainer = document.getElementById("family-filter-pills");
    var resultsList = document.getElementById("err-results-list");
    var emptyState = document.getElementById("err-empty-state");
    var detailPanel = document.getElementById("err-detail-panel");
    var summaryEl = document.getElementById("err-result-summary");
    var perfEl = document.getElementById("err-perf-stat");
    var commitBadge = document.getElementById("errors-commit-badge");
    var heroDiagCount = document.getElementById("hero-diag-count");
    var heroAdviseCount = document.getElementById("hero-advise-count");

    if (!searchInput || !resultsList || !detailPanel) return;

    var allItems = normalizeItems(index);
    var families = collectFamilies(index);
    var recipeById = Object.create(null);
    if (Array.isArray(index.recipes)) {
      for (var rIdx = 0; rIdx < index.recipes.length; rIdx++) {
        var rObj = index.recipes[rIdx];
        if (rObj && rObj.id) {
          recipeById[rObj.id] = rObj;
        }
      }
    }

    if (index.stats) {
      if (heroDiagCount && typeof index.stats.diagnostic_count === "number") {
        heroDiagCount.textContent = String(index.stats.diagnostic_count);
      }
      if (heroAdviseCount && typeof index.stats.advise_rule_count === "number") {
        heroAdviseCount.textContent = String(index.stats.advise_rule_count);
      }
    }
    if (commitBadge && index.source_commit) {
      commitBadge.textContent = "commit: " + String(index.source_commit).slice(0, 12);
    }

    // Populate dynamic family pills
    if (familyContainer) {
      var famHtml = ['<button class="pill" type="button" data-family="All" aria-pressed="true">All</button>'];
      for (var f = 0; f < families.length; f++) {
        var fam = families[f];
        famHtml.push(
          '<button class="pill" type="button" data-family="' +
            escapeHtml(fam.name) +
            '" aria-pressed="false">' +
            escapeHtml(fam.name) +
            ' <span class="tabular">(' +
            fam.count +
            ")</span></button>"
        );
      }
      familyContainer.innerHTML = famHtml.join("");
    }

    var state = {
      q: "",
      family: "All",
      kind: "all",
      code: ""
    };
    var filtered = [];
    var activeIndex = 0;
    var suppressHashSync = false;

    function syncPills() {
      if (kindContainer) {
        var kPills = kindContainer.querySelectorAll("[data-kind]");
        for (var i = 0; i < kPills.length; i++) {
          var kp = kPills[i];
          kp.setAttribute(
            "aria-pressed",
            kp.getAttribute("data-kind") === state.kind ? "true" : "false"
          );
        }
      }
      if (familyContainer) {
        var fPills = familyContainer.querySelectorAll("[data-family]");
        for (var j = 0; j < fPills.length; j++) {
          var fp = fPills[j];
          fp.setAttribute(
            "aria-pressed",
            fp.getAttribute("data-family") === state.family ? "true" : "false"
          );
        }
      }
      var quickPills = document.querySelectorAll("[data-quick-code]");
      for (var q = 0; q < quickPills.length; q++) {
        var qp = quickPills[q];
        qp.setAttribute(
          "aria-pressed",
          qp.getAttribute("data-quick-code") === state.code ? "true" : "false"
        );
      }
    }

    function writeHash() {
      if (suppressHashSync) return;
      var nextHash = serializeHashState(state);
      if (window.location.hash === nextHash) return;
      try {
        var base = window.location.pathname + window.location.search;
        window.history.replaceState(null, "", base + nextHash);
      } catch (_) {
        window.location.hash = nextHash;
      }
    }

    function renderDetail(item) {
      if (!item) {
        detailPanel.innerHTML =
          '<div class="empty-state"><p>No diagnostic selected.</p></div>';
        return;
      }

      var kindBadgeCls = badgeClassForKind(item.kind);
      var kindLabel =
        item.itemType === "advise" ? "advise (--advise)" : item.severity;
      var ruleBadges = item.rules
        .map(function (r) {
          return '<span class="badge badge--mode">' + escapeHtml(r) + "</span>";
        })
        .join("");

      var reservedBadge = item.reserved
        ? '<span class="badge badge--warning">reserved</span>'
        : "";

      var summaryBlock = "";
      if (item.itemType === "advise") {
        summaryBlock =
          '<div class="detail-box detail-box--muted">' +
          '<div class="detail-box__label">Canonical --advise Rule</div>' +
          "<p><strong>Triggers when:</strong> " +
          escapeHtml(item.what) +
          "</p>" +
          "<p><strong>Recommended fix:</strong> " +
          escapeHtml(item.fix) +
          "</p>" +
          "</div>";
      } else {
        summaryBlock =
          '<div class="detail-box detail-box--muted">' +
          '<div class="detail-box__label">Canonical Spec Summary</div>' +
          "<p>" +
          escapeHtml(item.summary) +
          "</p>" +
          "</div>";
      }

      var bottomBlock = "";
      if (item.itemType === "advise") {
        bottomBlock =
          '<div class="code-block">' +
          '<div class="code-block__header">' +
          '<span class="code-block__lang">Suppression directive (--advise)</span>' +
          '<button class="copy-btn" type="button" id="err-copy-bottom">Copy Directive</button>' +
          "</div>" +
          "<pre><code>" +
          escapeHtml(item.directive) +
          "</code></pre>" +
          "</div>";
      } else {
        bottomBlock =
          '<div class="code-block">' +
          '<div class="code-block__header">' +
          '<span class="code-block__lang">caiman-proto --diagnostics=json (schema 1)</span>' +
          '<button class="copy-btn" type="button" id="err-copy-bottom">Copy JSON</button>' +
          "</div>" +
          "<pre><code>" +
          escapeHtml(item.diagnostic_json_pretty || "{}") +
          "</code></pre>" +
          "</div>";
      }

      var recipesBlock = "";
      if (item.recipe_ids && item.recipe_ids.length > 0) {
        var recipeCards = [];
        for (var r = 0; r < item.recipe_ids.length; r++) {
          var rid = item.recipe_ids[r];
          var rec = recipeById[rid];
          var numStr = rec ? "#" + safeStr(rec.num) : "#" + safeStr(rid).slice(0, 3);
          var titleStr = rec ? rec.title : rid;
          var goalStr = rec && rec.goal ? rec.goal : "";
          recipeCards.push(
            '<a class="recipe-link-card" href="recipes.html#id=' +
              encodeURIComponent(rid) +
              '">' +
              '<div class="recipe-link-card__head">' +
              '<span class="badge badge--advise">' +
              escapeHtml(numStr) +
              "</span>" +
              '<span class="recipe-link-card__title">' +
              escapeHtml(titleStr) +
              "</span>" +
              "</div>" +
              (goalStr
                ? '<div class="recipe-link-card__goal">' +
                  escapeHtml(goalStr) +
                  "</div>"
                : "") +
              "</a>"
          );
        }
        recipesBlock =
          '<div class="detail-box">' +
          '<div class="detail-box__label">Verified Recipes Using This Code</div>' +
          '<div class="recipe-links-list">' +
          recipeCards.join("") +
          "</div>" +
          "</div>";
      }

      detailPanel.innerHTML =
        '<div class="detail-panel__top">' +
        "<div>" +
        '<div class="badge-row">' +
        '<span class="badge ' +
        kindBadgeCls +
        '">' +
        escapeHtml(item.code) +
        "</span>" +
        '<span class="badge ' +
        kindBadgeCls +
        '">' +
        escapeHtml(kindLabel) +
        "</span>" +
        '<span class="badge badge--layer">' +
        escapeHtml(item.family) +
        "</span>" +
        ruleBadges +
        reservedBadge +
        "</div>" +
        '<h2 class="detail-panel__title">' +
        escapeHtml(item.title) +
        "</h2>" +
        '<div class="card__meta">source: <code>' +
        escapeHtml(item.source_ref) +
        "</code></div>" +
        "</div>" +
        '<button class="btn btn--primary" type="button" id="err-copy-ai-context">Copy AI Fix Context</button>' +
        "</div>" +
        summaryBlock +
        '<div class="detail-box">' +
        '<div class="detail-box__label">Plain Web-Developer Explanation</div>' +
        "<p>" +
        escapeHtml(item.plain_explanation) +
        "</p>" +
        "</div>" +
        recipesBlock +
        '<div class="split-compare">' +
        '<div class="split-compare__col">' +
        '<div class="split-compare__label split-compare__label--fail">Por qu&eacute; lo rechaza el checker / Why the checker rejects it</div>' +
        '<div class="code-block">' +
        '<div class="code-block__header">' +
        '<span class="code-block__lang">failing (.cm)</span>' +
        '<button class="copy-btn" type="button" id="err-copy-fail">Copy</button>' +
        "</div>" +
        "<pre><code>" +
        escapeHtml(item.failing_snippet) +
        "</code></pre>" +
        "</div>" +
        "</div>" +
        '<div class="split-compare__col">' +
        '<div class="split-compare__label split-compare__label--fix">C&oacute;mo corregirlo / How to fix it</div>' +
        '<div class="code-block">' +
        '<div class="code-block__header">' +
        '<span class="code-block__lang">fixed (.cm)</span>' +
        '<button class="copy-btn" type="button" id="err-copy-fix">Copy</button>' +
        "</div>" +
        "<pre><code>" +
        escapeHtml(item.fixed_snippet) +
        "</code></pre>" +
        "</div>" +
        "</div>" +
        "</div>" +
        bottomBlock;

      var copyAiBtn = document.getElementById("err-copy-ai-context");
      var copyFailBtn = document.getElementById("err-copy-fail");
      var copyFixBtn = document.getElementById("err-copy-fix");
      var copyBottomBtn = document.getElementById("err-copy-bottom");

      if (copyAiBtn) {
        copyAiBtn.addEventListener("click", function () {
          copyTextToClipboard(formatAiFixContext(item), copyAiBtn);
        });
      }
      if (copyFailBtn) {
        copyFailBtn.addEventListener("click", function () {
          copyTextToClipboard(item.failing_snippet, copyFailBtn);
        });
      }
      if (copyFixBtn) {
        copyFixBtn.addEventListener("click", function () {
          copyTextToClipboard(item.fixed_snippet, copyFixBtn);
        });
      }
      if (copyBottomBtn) {
        copyBottomBtn.addEventListener("click", function () {
          var payload =
            item.itemType === "advise"
              ? item.directive
              : item.diagnostic_json_pretty || "{}";
          copyTextToClipboard(payload, copyBottomBtn);
        });
      }
    }

    function renderResultsList() {
      if (filtered.length === 0) {
        resultsList.innerHTML = "";
        resultsList.hidden = true;
        if (emptyState) emptyState.hidden = false;
        renderDetail(null);
        return;
      }

      resultsList.hidden = false;
      if (emptyState) emptyState.hidden = true;

      var html = [];
      for (var i = 0; i < filtered.length; i++) {
        var item = filtered[i];
        var isActive = i === activeIndex;
        var badgeCls = badgeClassForKind(item.kind);
        var rulesText = item.rules.join(", ");
        html.push(
          '<button class="result-row" type="button" role="option" data-index="' +
            i +
            '" data-code="' +
            escapeHtml(item.code) +
            '" data-active="' +
            (isActive ? "true" : "false") +
            '" aria-selected="' +
            (isActive ? "true" : "false") +
            '">' +
            '<div class="result-row__top">' +
            '<span class="badge ' +
            badgeCls +
            '">' +
            escapeHtml(item.code) +
            "</span>" +
            '<span class="badge badge--layer">' +
            escapeHtml(item.family) +
            "</span>" +
            "</div>" +
            '<div class="result-row__title">' +
            escapeHtml(item.title) +
            "</div>" +
            '<div class="result-row__meta">' +
            "<span>" +
            escapeHtml(rulesText) +
            "</span>" +
            (item.reserved ? '<span class="badge badge--warning">reserved</span>' : "") +
            "</div>" +
            "</button>"
        );
      }

      resultsList.innerHTML = html.join("");
      renderDetail(filtered[activeIndex]);
    }

    function setActiveIndex(nextIndex, shouldScroll) {
      if (filtered.length === 0) return;
      var clamped = Math.max(0, Math.min(filtered.length - 1, nextIndex));
      var prevRow = resultsList.querySelector('.result-row[data-active="true"]');
      if (prevRow) {
        prevRow.setAttribute("data-active", "false");
        prevRow.setAttribute("aria-selected", "false");
      }
      activeIndex = clamped;
      state.code = filtered[activeIndex].code;
      var nextRow = resultsList.querySelector(
        '.result-row[data-index="' + activeIndex + '"]'
      );
      if (nextRow) {
        nextRow.setAttribute("data-active", "true");
        nextRow.setAttribute("aria-selected", "true");
        if (shouldScroll) {
          nextRow.scrollIntoView({ block: "nearest" });
        }
      }
      renderDetail(filtered[activeIndex]);
      syncPills();
      writeHash();
    }

    function runUpdate(preferredCode) {
      var t0 =
        typeof performance !== "undefined" && performance.now
          ? performance.now()
          : Date.now();
      filtered = searchItems(allItems, state);
      var t1 =
        typeof performance !== "undefined" && performance.now
          ? performance.now()
          : Date.now();

      var nextIndex = 0;
      var targetCode = preferredCode || state.code;
      if (targetCode) {
        for (var i = 0; i < filtered.length; i++) {
          if (filtered[i].code === targetCode) {
            nextIndex = i;
            break;
          }
        }
      }
      activeIndex = nextIndex;
      if (filtered.length > 0) {
        state.code = filtered[activeIndex].code;
      } else {
        state.code = "";
      }

      if (summaryEl) {
        summaryEl.textContent =
          "Showing " +
          filtered.length +
          " of " +
          allItems.length +
          " diagnostics & advise rules";
      }
      if (perfEl) {
        var elapsed = Math.max(0.1, t1 - t0);
        perfEl.textContent = elapsed.toFixed(1) + " ms";
      }

      syncPills();
      renderResultsList();
      writeHash();
    }

    function applyHashFromUrl() {
      suppressHashSync = true;
      var parsed = parseHashState(window.location.hash);
      state.q = parsed.q;
      state.family = parsed.family || "All";
      state.kind = parsed.kind || "all";
      state.code = parsed.code || "";
      searchInput.value = state.q;
      suppressHashSync = false;
      runUpdate(state.code);
    }

    function resetAll() {
      state.q = "";
      state.family = "All";
      state.kind = "all";
      state.code = "";
      searchInput.value = "";
      runUpdate("");
    }

    // Event bindings
    searchInput.addEventListener("input", function () {
      state.q = searchInput.value;
      runUpdate("");
    });

    resultsList.addEventListener("click", function (e) {
      var row = e.target.closest(".result-row");
      if (!row) return;
      var idxAttr = parseInt(row.getAttribute("data-index"), 10);
      if (!isNaN(idxAttr)) {
        setActiveIndex(idxAttr, false);
      }
    });

    if (kindContainer) {
      kindContainer.addEventListener("click", function (e) {
        var pill = e.target.closest("[data-kind]");
        if (!pill) return;
        var nextKind = pill.getAttribute("data-kind") || "all";
        state.kind = nextKind;
        if (nextKind === "advise" && state.family !== "All") {
          state.family = "All";
        }
        runUpdate("");
      });
    }

    if (familyContainer) {
      familyContainer.addEventListener("click", function (e) {
        var pill = e.target.closest("[data-family]");
        if (!pill) return;
        var nextFamily = pill.getAttribute("data-family") || "All";
        state.family = nextFamily;
        if (nextFamily !== "All" && state.kind === "advise") {
          state.kind = "all";
        }
        runUpdate("");
      });
    }

    document.querySelectorAll("[data-quick-code]").forEach(function (btn) {
      btn.addEventListener("click", function () {
        var code = btn.getAttribute("data-quick-code") || "";
        state.q = code;
        state.family = "All";
        state.kind = "all";
        state.code = code;
        searchInput.value = code;
        runUpdate(code);
      });
    });

    if (clearBtn) {
      clearBtn.addEventListener("click", function () {
        resetAll();
        searchInput.focus();
      });
    }
    if (emptyResetBtn) {
      emptyResetBtn.addEventListener("click", function () {
        resetAll();
        searchInput.focus();
      });
    }

    // Keyboard shortcuts: / focus, Up/Down navigate, Enter select, Esc clear/blur
    document.addEventListener("keydown", function (e) {
      var activeEl = document.activeElement;
      var tag = activeEl ? activeEl.tagName.toLowerCase() : "";
      var inTextField =
        tag === "input" || tag === "textarea" || tag === "select";

      if (e.key === "/" && !e.metaKey && !e.ctrlKey && !e.altKey && !inTextField) {
        e.preventDefault();
        searchInput.focus();
        searchInput.select();
        return;
      }

      if (e.key === "Escape") {
        if (searchInput.value) {
          e.preventDefault();
          state.q = "";
          searchInput.value = "";
          runUpdate("");
        } else if (activeEl === searchInput) {
          searchInput.blur();
        }
        return;
      }

      if (e.key === "ArrowDown" && !e.metaKey && !e.ctrlKey && !e.altKey) {
        if (filtered.length > 0 && (!inTextField || activeEl === searchInput)) {
          e.preventDefault();
          setActiveIndex(activeIndex + 1, true);
        }
        return;
      }

      if (e.key === "ArrowUp" && !e.metaKey && !e.ctrlKey && !e.altKey) {
        if (filtered.length > 0 && (!inTextField || activeEl === searchInput)) {
          e.preventDefault();
          setActiveIndex(activeIndex - 1, true);
        }
        return;
      }

      if (e.key === "Enter" && activeEl === searchInput) {
        if (filtered.length > 0) {
          e.preventDefault();
          setActiveIndex(activeIndex, true);
          var copyBtn = document.getElementById("err-copy-ai-context");
          if (copyBtn) copyBtn.focus();
        }
      }
    });

    window.addEventListener("hashchange", applyHashFromUrl);
    applyHashFromUrl();
  }

  if (typeof document !== "undefined") {
    if (document.readyState === "loading") {
      document.addEventListener("DOMContentLoaded", initBrowser);
    } else {
      initBrowser();
    }
  }

  return {
    normalizeItems: normalizeItems,
    collectFamilies: collectFamilies,
    searchItems: searchItems,
    formatAiFixContext: formatAiFixContext,
    parseHashState: parseHashState,
    serializeHashState: serializeHashState
  };
});
