/*
 * Copyright 2026 Caiman contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * Caiman Recipes Tour — offline client-side search and Wrong-vs-Fix comparator
 * over window.CAIMAN_INDEX.recipes (file:// compatible, zero external deps).
 */
(function (root, factory) {
  "use strict";
  if (typeof module === "object" && module.exports) {
    module.exports = factory();
  } else {
    root.CaimanRecipesSearch = factory();
  }
})(typeof globalThis !== "undefined" ? globalThis : window, function () {
  "use strict";

  var RUNTIME_FAILURE_VALUE = "__runtime_failure__";
  var RUNTIME_FAILURE_LABEL = "runtime/test failure";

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

  function renderInlineCode(text) {
    var raw = safeStr(text);
    var parts = raw.split("`");
    var out = [];
    for (var i = 0; i < parts.length; i++) {
      if (i % 2 === 1) {
        out.push("<code>" + escapeHtml(parts[i]) + "</code>");
      } else {
        out.push(escapeHtml(parts[i]));
      }
    }
    return out.join("");
  }

  function normalizeRecipes(index) {
    var idx = index || {};
    var rawRecipes = Array.isArray(idx.recipes) ? idx.recipes : [];
    var items = [];
    for (var i = 0; i < rawRecipes.length; i++) {
      var r = rawRecipes[i];
      if (!r) continue;
      var tags = Array.isArray(r.tags) ? r.tags.slice() : [];
      var errorCodes = Array.isArray(r.error_codes) ? r.error_codes.slice() : [];
      var whySafe = Array.isArray(r.why_safe) ? r.why_safe.slice() : [];
      var guideSections = Array.isArray(r.guide_sections) ? r.guide_sections.slice() : [];
      var seeAlso = Array.isArray(r.see_also) ? r.see_also.slice() : [];
      var item = {
        id: safeStr(r.id),
        num: safeStr(r.num || safeStr(r.id).slice(0, 3)),
        title: safeStr(r.title),
        goal: safeStr(r.goal),
        tags: tags,
        guide_sections: guideSections,
        mode: safeStr(r.mode || "run").toLowerCase(),
        args: safeStr(r.args),
        doc_path: safeStr(r.doc_path),
        source_path: safeStr(r.source_path),
        wrong_path: safeStr(r.wrong_path),
        program: safeStr(r.program),
        output: safeStr(r.output),
        why_safe: whySafe,
        wrong_program: safeStr(r.wrong_program),
        error_message: safeStr(r.error_message),
        error_codes: errorCodes,
        fix_diff: safeStr(r.fix_diff),
        program_explanation: safeStr(r.program_explanation),
        wrong_explanation: safeStr(r.wrong_explanation),
        fix_explanation: safeStr(r.fix_explanation),
        see_also: seeAlso
      };
      item._idLower = item.id.toLowerCase();
      item._numLower = item.num.toLowerCase();
      item._titleLower = item.title.toLowerCase();
      item._goalLower = item.goal.toLowerCase();
      item._tagsLower = tags.map(function (t) {
        return safeStr(t).toLowerCase();
      });
      item._tagsJoined = item._tagsLower.join(" ");
      item._codesLower = errorCodes.map(function (c) {
        return safeStr(c).toLowerCase();
      });
      item._codesJoined = item._codesLower.join(" ");
      item._proseLower = [
        item.program_explanation,
        item.wrong_explanation,
        item.fix_explanation,
        whySafe.join(" "),
        item.error_message,
        item.args
      ]
        .join("\n")
        .toLowerCase();
      item._codeTextLower = [item.program, item.wrong_program, item.fix_diff]
        .join("\n")
        .toLowerCase();
      items.push(item);
    }
    items.sort(function (a, b) {
      return a.id < b.id ? -1 : a.id > b.id ? 1 : 0;
    });
    return items;
  }

  function collectTags(recipes) {
    var counts = Object.create(null);
    for (var i = 0; i < recipes.length; i++) {
      var tags = recipes[i].tags || [];
      for (var j = 0; j < tags.length; j++) {
        var t = tags[j];
        counts[t] = (counts[t] || 0) + 1;
      }
    }
    var list = Object.keys(counts).map(function (k) {
      return { name: k, count: counts[k] };
    });
    list.sort(function (a, b) {
      if (b.count !== a.count) return b.count - a.count;
      return a.name < b.name ? -1 : a.name > b.name ? 1 : 0;
    });
    return list;
  }

  function collectErrorCodes(recipes) {
    var counts = Object.create(null);
    var runtimeCount = 0;
    for (var i = 0; i < recipes.length; i++) {
      var codes = recipes[i].error_codes || [];
      if (codes.length === 0) {
        runtimeCount++;
      } else {
        for (var j = 0; j < codes.length; j++) {
          var c = codes[j];
          counts[c] = (counts[c] || 0) + 1;
        }
      }
    }
    var list = Object.keys(counts)
      .sort()
      .map(function (c) {
        return { value: c, label: c + " (" + counts[c] + ")" };
      });
    if (runtimeCount > 0) {
      list.push({
        value: RUNTIME_FAILURE_VALUE,
        label: RUNTIME_FAILURE_LABEL + " (" + runtimeCount + ")"
      });
    }
    return list;
  }

  function normalizeQueryTerm(raw) {
    var q = safeStr(raw).trim().toLowerCase();
    if (q.charAt(0) === "#") {
      q = q.slice(1);
    }
    return q;
  }

  function scoreRecipe(item, qLower, tokens) {
    if (!qLower) return 1;
    if (item._idLower === qLower || item._numLower === qLower) return 1000;
    if (item._idLower.indexOf(qLower) === 0 || item._numLower.indexOf(qLower) === 0) return 900;

    var i;
    for (i = 0; i < item._codesLower.length; i++) {
      if (item._codesLower[i] === qLower) return 860;
    }
    for (i = 0; i < item._tagsLower.length; i++) {
      if (item._tagsLower[i] === qLower) return 800;
    }
    if (item._titleLower.indexOf(qLower) !== -1) return 720;
    if (item._goalLower.indexOf(qLower) !== -1) return 640;

    var score = 0;
    for (i = 0; i < tokens.length; i++) {
      var tok = tokens[i];
      if (item._idLower.indexOf(tok) !== -1 || item._numLower.indexOf(tok) !== -1) {
        score += 120;
      } else if (item._codesJoined.indexOf(tok) !== -1) {
        score += 110;
      } else if (
        item.error_codes.length === 0 &&
        RUNTIME_FAILURE_LABEL.indexOf(tok) !== -1
      ) {
        score += 100;
      } else if (item._tagsJoined.indexOf(tok) !== -1) {
        score += 90;
      } else if (item._titleLower.indexOf(tok) !== -1) {
        score += 80;
      } else if (item._goalLower.indexOf(tok) !== -1) {
        score += 65;
      } else if (item._proseLower.indexOf(tok) !== -1) {
        score += 45;
      } else if (item._codeTextLower.indexOf(tok) !== -1) {
        score += 25;
      } else {
        return 0;
      }
    }
    return score;
  }

  function searchRecipes(recipes, opts) {
    var options = opts || {};
    var qNorm = normalizeQueryTerm(options.q);
    var tag = safeStr(options.tag || "All");
    var mode = safeStr(options.mode || "all").toLowerCase();
    var code = safeStr(options.code || "All");

    var tokens = qNorm
      ? qNorm
          .split(/\s+/)
          .map(normalizeQueryTerm)
          .filter(Boolean)
      : [];

    var scored = [];
    for (var i = 0; i < recipes.length; i++) {
      var item = recipes[i];
      if (mode !== "all" && item.mode !== mode) continue;
      if (tag !== "All" && item.tags.indexOf(tag) === -1) continue;
      if (code !== "All") {
        if (code === RUNTIME_FAILURE_VALUE || code === RUNTIME_FAILURE_LABEL) {
          if (item.error_codes.length !== 0) continue;
        } else if (item.error_codes.indexOf(code) === -1) {
          continue;
        }
      }
      var s = scoreRecipe(item, qNorm, tokens);
      if (s > 0) {
        scored.push({ item: item, score: s });
      }
    }

    if (qNorm) {
      scored.sort(function (a, b) {
        if (b.score !== a.score) return b.score - a.score;
        return a.item.id < b.item.id ? -1 : a.item.id > b.item.id ? 1 : 0;
      });
    }

    return scored.map(function (entry) {
      return entry.item;
    });
  }

  function parseHashState(hashStr) {
    var raw = safeStr(hashStr);
    if (raw.charAt(0) === "#") raw = raw.slice(1);
    var state = { id: "", q: "", tag: "All", mode: "all", code: "All" };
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
        // Ignore malformed percent-encoding
      }
      if (key === "id" && val) state.id = val;
      else if (key === "q") state.q = val;
      else if (key === "tag" && val) state.tag = val;
      else if (key === "mode" && val) state.mode = val.toLowerCase();
      else if (key === "code" && val) {
        state.code = val === RUNTIME_FAILURE_LABEL ? RUNTIME_FAILURE_VALUE : val;
      }
    }
    return state;
  }

  function serializeHashState(state) {
    var params = [];
    if (state.id) params.push("id=" + encodeURIComponent(state.id));
    if (state.q) params.push("q=" + encodeURIComponent(state.q));
    if (state.tag && state.tag !== "All") {
      params.push("tag=" + encodeURIComponent(state.tag));
    }
    if (state.mode && state.mode !== "all") {
      params.push("mode=" + encodeURIComponent(state.mode));
    }
    if (state.code && state.code !== "All") {
      var codeOut =
        state.code === RUNTIME_FAILURE_VALUE ? RUNTIME_FAILURE_LABEL : state.code;
      params.push("code=" + encodeURIComponent(codeOut));
    }
    return params.length ? "#" + params.join("&") : "";
  }

  function renderDiffHtml(diffText) {
    var lines = safeStr(diffText).split("\n");
    var html = [];
    for (var i = 0; i < lines.length; i++) {
      var line = lines[i];
      var cls = "diff-line--ctx";
      if (line.indexOf("---") === 0 || line.indexOf("+++") === 0) {
        cls = "diff-line--meta";
      } else if (line.indexOf("@@") === 0) {
        cls = "diff-line--hunk";
      } else if (line.charAt(0) === "+") {
        cls = "diff-line--add";
      } else if (line.charAt(0) === "-") {
        cls = "diff-line--del";
      }
      html.push('<span class="diff-line ' + cls + '">' + escapeHtml(line || " ") + "</span>");
    }
    return html.join("");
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

  function badgeClassForCode(code) {
    if (code.charAt(0) === "W") return "badge--warning";
    if (code.charAt(0) === "H") return "badge--hint";
    return "badge--error";
  }

  function renderCodeBadges(item, clickable) {
    if (!item.error_codes || item.error_codes.length === 0) {
      return '<span class="badge badge--warning">' + escapeHtml(RUNTIME_FAILURE_LABEL) + "</span>";
    }
    var out = [];
    for (var i = 0; i < item.error_codes.length; i++) {
      var c = item.error_codes[i];
      var cls = badgeClassForCode(c);
      if (clickable) {
        out.push(
          '<a class="badge ' +
            cls +
            ' badge-link" href="errors.html#code=' +
            encodeURIComponent(c) +
            '" title="Inspect ' +
            escapeHtml(c) +
            ' in Error Explorer">' +
            escapeHtml(c) +
            " &rarr;</a>"
        );
      } else {
        out.push('<span class="badge ' + cls + '">' + escapeHtml(c) + "</span>");
      }
    }
    return out.join("");
  }

  function initBrowser() {
    if (typeof document === "undefined" || typeof window === "undefined") return;
    var index = window.CAIMAN_INDEX;
    if (!index) return;

    var searchInput = document.getElementById("rec-search-input");
    var codeSelect = document.getElementById("rec-code-select");
    var clearBtn = document.getElementById("rec-clear-btn");
    var emptyResetBtn = document.getElementById("rec-empty-reset");
    var modeContainer = document.getElementById("mode-filter-pills");
    var tagContainer = document.getElementById("tag-filter-pills");
    var resultsList = document.getElementById("rec-results-list");
    var emptyState = document.getElementById("rec-empty-state");
    var detailPanel = document.getElementById("rec-detail-panel");
    var summaryEl = document.getElementById("rec-result-summary");
    var perfEl = document.getElementById("rec-perf-stat");
    var commitBadge = document.getElementById("recipes-commit-badge");
    var heroCount = document.getElementById("hero-recipe-count");

    if (!searchInput || !resultsList || !detailPanel) return;

    var allRecipes = normalizeRecipes(index);
    var allTags = collectTags(allRecipes);
    var allCodes = collectErrorCodes(allRecipes);

    if (heroCount) {
      heroCount.textContent = String(allRecipes.length);
    }
    if (commitBadge && index.source_commit) {
      commitBadge.textContent = "commit: " + String(index.source_commit).slice(0, 12);
    }

    if (codeSelect) {
      var codeOpts = ['<option value="All">All error codes</option>'];
      for (var c = 0; c < allCodes.length; c++) {
        codeOpts.push(
          '<option value="' +
            escapeHtml(allCodes[c].value) +
            '">' +
            escapeHtml(allCodes[c].label) +
            "</option>"
        );
      }
      codeSelect.innerHTML = codeOpts.join("");
    }

    if (tagContainer) {
      var tagHtml = [
        '<button class="pill" type="button" data-tag="All" aria-pressed="true">All</button>'
      ];
      for (var t = 0; t < allTags.length; t++) {
        tagHtml.push(
          '<button class="pill" type="button" data-tag="' +
            escapeHtml(allTags[t].name) +
            '" aria-pressed="false">' +
            escapeHtml(allTags[t].name) +
            ' <span class="tabular">(' +
            allTags[t].count +
            ")</span></button>"
        );
      }
      tagContainer.innerHTML = tagHtml.join("");
    }

    var state = {
      id: "",
      q: "",
      tag: "All",
      mode: "all",
      code: "All"
    };
    var compareView = "split";
    var filtered = [];
    var activeIndex = 0;
    var suppressHashSync = false;

    function syncControls() {
      if (modeContainer) {
        var mPills = modeContainer.querySelectorAll("[data-mode]");
        for (var i = 0; i < mPills.length; i++) {
          mPills[i].setAttribute(
            "aria-pressed",
            mPills[i].getAttribute("data-mode") === state.mode ? "true" : "false"
          );
        }
      }
      if (tagContainer) {
        var tPills = tagContainer.querySelectorAll("[data-tag]");
        for (var j = 0; j < tPills.length; j++) {
          tPills[j].setAttribute(
            "aria-pressed",
            tPills[j].getAttribute("data-tag") === state.tag ? "true" : "false"
          );
        }
      }
      if (codeSelect) {
        codeSelect.value = state.code || "All";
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

    function applyCompareView() {
      var tabs = detailPanel.querySelectorAll("[data-compare-view]");
      for (var i = 0; i < tabs.length; i++) {
        tabs[i].setAttribute(
          "aria-pressed",
          tabs[i].getAttribute("data-compare-view") === compareView ? "true" : "false"
        );
      }
      var splitPane = detailPanel.querySelector('[data-pane="split"]');
      var wrongCol = detailPanel.querySelector('[data-pane-col="wrong"]');
      var validCol = detailPanel.querySelector('[data-pane-col="valid"]');
      var diffPane = detailPanel.querySelector('[data-pane="diff"]');

      if (!splitPane || !wrongCol || !validCol || !diffPane) return;

      if (compareView === "split") {
        splitPane.hidden = false;
        splitPane.className = "split-compare";
        wrongCol.hidden = false;
        validCol.hidden = false;
        diffPane.hidden = false;
      } else if (compareView === "wrong") {
        splitPane.hidden = false;
        splitPane.className = "comparator-stack";
        wrongCol.hidden = false;
        validCol.hidden = true;
        diffPane.hidden = false;
      } else if (compareView === "valid") {
        splitPane.hidden = false;
        splitPane.className = "comparator-stack";
        wrongCol.hidden = true;
        validCol.hidden = false;
        diffPane.hidden = true;
      } else if (compareView === "diff") {
        splitPane.hidden = true;
        diffPane.hidden = false;
      }
    }

    function renderDetail(item) {
      if (!item) {
        detailPanel.innerHTML =
          '<div class="empty-state"><p>No recipe selected.</p></div>';
        return;
      }

      var guideBadge = item.guide_sections.length
        ? '<span class="badge badge--layer">Guide &sect;' +
          escapeHtml(item.guide_sections.join(", ")) +
          "</span>"
        : "";
      var argsBadge = item.args
        ? '<span class="badge badge--mode">' + escapeHtml(item.args) + "</span>"
        : "";
      var tagBadges = item.tags
        .map(function (t) {
          return '<span class="tag-chip">' + escapeHtml(t) + "</span>";
        })
        .join("");

      var safeItems = item.why_safe
        .map(function (line) {
          return "<li>" + renderInlineCode(line) + "</li>";
        })
        .join("");
      var seeItems = item.see_also
        .map(function (line) {
          return "<li>" + renderInlineCode(line) + "</li>";
        })
        .join("");

      var wrongLabel =
        item.error_codes.length === 0
          ? "Runtime / --seed failure output"
          : "Compiler message";

      var runNote = item.mode === "test" ? "caiman-proto test output" : "Program output (interp & C)";

      detailPanel.innerHTML =
        '<div class="detail-panel__top">' +
        "<div>" +
        '<div class="badge-row">' +
        '<span class="badge badge--advise">#' +
        escapeHtml(item.num) +
        "</span>" +
        '<span class="badge badge--mode">mode: ' +
        escapeHtml(item.mode) +
        "</span>" +
        argsBadge +
        renderCodeBadges(item, true) +
        guideBadge +
        "</div>" +
        '<h2 class="detail-panel__title">' +
        escapeHtml(item.title) +
        "</h2>" +
        '<p class="detail-panel__goal">' +
        renderInlineCode(item.goal) +
        "</p>" +
        '<div class="badge-row" style="margin-bottom: 6px;">' +
        tagBadges +
        "</div>" +
        '<div class="card__meta">doc: <code>' +
        escapeHtml(item.doc_path) +
        "</code> &middot; src: <code>" +
        escapeHtml(item.source_path) +
        "</code></div>" +
        "</div>" +
        '<div class="detail-actions">' +
        '<button class="btn btn--primary btn--sm" type="button" id="rec-copy-valid">Copy Valid</button>' +
        '<button class="btn btn--secondary btn--sm" type="button" id="rec-copy-wrong">Copy Wrong</button>' +
        '<button class="btn btn--secondary btn--sm" type="button" id="rec-copy-diff">Copy Fix Diff</button>' +
        "</div>" +
        "</div>" +
        '<div class="comparator-bar">' +
        '<span class="filter-group__label">Wrong vs Fix Comparator</span>' +
        '<div class="comparator-tabs" role="group" aria-label="Comparator layout">' +
        '<button class="comparator-tab" type="button" data-compare-view="split" aria-pressed="true">Split Compare</button>' +
        '<button class="comparator-tab" type="button" data-compare-view="wrong" aria-pressed="false">Wrong + Error</button>' +
        '<button class="comparator-tab" type="button" data-compare-view="valid" aria-pressed="false">Working + Output</button>' +
        '<button class="comparator-tab" type="button" data-compare-view="diff" aria-pressed="false">Fix Diff</button>' +
        "</div>" +
        "</div>" +
        '<div class="split-compare" data-pane="split">' +
        '<div class="split-compare__col" data-pane-col="wrong">' +
        '<div class="split-compare__label split-compare__label--fail">Wrong Attempt</div>' +
        (item.wrong_explanation
          ? '<p class="muted-note">' + renderInlineCode(item.wrong_explanation) + "</p>"
          : "") +
        '<div class="code-block">' +
        '<div class="code-block__header">' +
        '<span class="code-block__lang">' +
        escapeHtml(item.wrong_path) +
        "</span>" +
        '<button class="copy-btn" type="button" id="rec-copy-wrong-pane">Copy</button>' +
        "</div>" +
        "<pre><code>" +
        escapeHtml(item.wrong_program) +
        "</code></pre>" +
        "</div>" +
        '<div class="code-block">' +
        '<div class="code-block__header">' +
        '<span class="code-block__lang">' +
        escapeHtml(wrongLabel) +
        "</span>" +
        '<button class="copy-btn" type="button" id="rec-copy-err-pane">Copy</button>' +
        "</div>" +
        "<pre><code>" +
        escapeHtml(item.error_message) +
        "</code></pre>" +
        "</div>" +
        "</div>" +
        '<div class="split-compare__col" data-pane-col="valid">' +
        '<div class="split-compare__label split-compare__label--fix">Working Program</div>' +
        (item.program_explanation
          ? '<p class="muted-note">' + renderInlineCode(item.program_explanation) + "</p>"
          : "") +
        '<div class="code-block">' +
        '<div class="code-block__header">' +
        '<span class="code-block__lang">' +
        escapeHtml(item.source_path) +
        "</span>" +
        '<button class="copy-btn" type="button" id="rec-copy-valid-pane">Copy</button>' +
        "</div>" +
        "<pre><code>" +
        escapeHtml(item.program) +
        "</code></pre>" +
        "</div>" +
        '<div class="code-block">' +
        '<div class="code-block__header">' +
        '<span class="code-block__lang">' +
        escapeHtml(runNote) +
        "</span>" +
        '<button class="copy-btn" type="button" id="rec-copy-out-pane">Copy</button>' +
        "</div>" +
        "<pre><code>" +
        escapeHtml(item.output) +
        "</code></pre>" +
        "</div>" +
        "</div>" +
        "</div>" +
        '<div class="comparator-pane" data-pane="diff">' +
        '<div class="detail-box">' +
        '<div class="detail-box__label">Unified Fix Diff (wrong &rarr; right)</div>' +
        (item.fix_explanation
          ? "<p>" + renderInlineCode(item.fix_explanation) + "</p>"
          : "") +
        '<div class="code-block" style="margin-top: 8px;">' +
        '<div class="code-block__header">' +
        '<span class="code-block__lang">unified diff</span>' +
        '<button class="copy-btn" type="button" id="rec-copy-diff-pane">Copy Diff</button>' +
        "</div>" +
        '<pre class="diff-pre"><code>' +
        renderDiffHtml(item.fix_diff) +
        "</code></pre>" +
        "</div>" +
        "</div>" +
        "</div>" +
        '<div class="detail-box">' +
        '<div class="detail-box__label">Why It Is Safe</div>' +
        '<ul class="safe-list">' +
        safeItems +
        "</ul>" +
        "</div>" +
        (seeItems
          ? '<div class="detail-box"><div class="detail-box__label">See Also</div><ul class="see-also-list">' +
            seeItems +
            "</ul></div>"
          : "");

      applyCompareView();

      var tabs = detailPanel.querySelectorAll("[data-compare-view]");
      for (var t = 0; t < tabs.length; t++) {
        tabs[t].addEventListener("click", function () {
          compareView = this.getAttribute("data-compare-view") || "split";
          applyCompareView();
        });
      }

      var copyBindings = [
        ["rec-copy-valid", item.program],
        ["rec-copy-valid-pane", item.program],
        ["rec-copy-wrong", item.wrong_program],
        ["rec-copy-wrong-pane", item.wrong_program],
        ["rec-copy-diff", item.fix_diff],
        ["rec-copy-diff-pane", item.fix_diff],
        ["rec-copy-err-pane", item.error_message],
        ["rec-copy-out-pane", item.output]
      ];
      for (var b = 0; b < copyBindings.length; b++) {
        (function (id, text) {
          var btn = document.getElementById(id);
          if (btn) {
            btn.addEventListener("click", function () {
              copyTextToClipboard(text, btn);
            });
          }
        })(copyBindings[b][0], copyBindings[b][1]);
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
        html.push(
          '<button class="result-row" type="button" role="option" data-index="' +
            i +
            '" data-id="' +
            escapeHtml(item.id) +
            '" data-active="' +
            (isActive ? "true" : "false") +
            '" aria-selected="' +
            (isActive ? "true" : "false") +
            '">' +
            '<div class="result-row__top">' +
            '<div class="badge-row">' +
            '<span class="badge badge--advise">#' +
            escapeHtml(item.num) +
            "</span>" +
            renderCodeBadges(item, false) +
            "</div>" +
            '<span class="badge badge--mode">' +
            escapeHtml(item.mode) +
            "</span>" +
            "</div>" +
            '<div class="result-row__title">' +
            escapeHtml(item.title) +
            "</div>" +
            '<div class="result-row__goal">' +
            escapeHtml(item.goal) +
            "</div>" +
            '<div class="result-row__meta">' +
            item.tags
              .slice(0, 4)
              .map(function (t) {
                return '<span class="tag-chip">' + escapeHtml(t) + "</span>";
              })
              .join("") +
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
      state.id = filtered[activeIndex].id;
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
      syncControls();
      writeHash();
    }

    function runUpdate(preferredId) {
      var t0 =
        typeof performance !== "undefined" && performance.now
          ? performance.now()
          : Date.now();
      filtered = searchRecipes(allRecipes, state);
      var t1 =
        typeof performance !== "undefined" && performance.now
          ? performance.now()
          : Date.now();

      var nextIndex = 0;
      var targetId = preferredId || state.id;
      if (targetId) {
        for (var i = 0; i < filtered.length; i++) {
          if (filtered[i].id === targetId || filtered[i].num === targetId) {
            nextIndex = i;
            break;
          }
        }
      }
      activeIndex = nextIndex;
      state.id = filtered.length > 0 ? filtered[activeIndex].id : "";

      if (summaryEl) {
        summaryEl.textContent =
          "Showing " + filtered.length + " of " + allRecipes.length + " verified recipes";
      }
      if (perfEl) {
        var elapsed = Math.max(0.1, t1 - t0);
        perfEl.textContent = elapsed.toFixed(1) + " ms";
      }

      syncControls();
      renderResultsList();
      writeHash();
    }

    function applyHashFromUrl() {
      suppressHashSync = true;
      var parsed = parseHashState(window.location.hash);
      state.id = parsed.id || "";
      state.q = parsed.q || "";
      state.tag = parsed.tag || "All";
      state.mode = parsed.mode || "all";
      state.code = parsed.code || "All";
      searchInput.value = state.q;
      suppressHashSync = false;
      runUpdate(state.id);
    }

    function resetAll() {
      state.id = "";
      state.q = "";
      state.tag = "All";
      state.mode = "all";
      state.code = "All";
      searchInput.value = "";
      runUpdate("");
    }

    searchInput.addEventListener("input", function () {
      state.q = searchInput.value;
      runUpdate("");
    });

    if (codeSelect) {
      codeSelect.addEventListener("change", function () {
        state.code = codeSelect.value || "All";
        runUpdate("");
      });
    }

    resultsList.addEventListener("click", function (e) {
      var row = e.target.closest(".result-row");
      if (!row) return;
      var idxAttr = parseInt(row.getAttribute("data-index"), 10);
      if (!isNaN(idxAttr)) {
        setActiveIndex(idxAttr, false);
      }
    });

    if (modeContainer) {
      modeContainer.addEventListener("click", function (e) {
        var pill = e.target.closest("[data-mode]");
        if (!pill) return;
        state.mode = pill.getAttribute("data-mode") || "all";
        runUpdate("");
      });
    }

    if (tagContainer) {
      tagContainer.addEventListener("click", function (e) {
        var pill = e.target.closest("[data-tag]");
        if (!pill) return;
        state.tag = pill.getAttribute("data-tag") || "All";
        runUpdate("");
      });
    }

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

    // Keyboard shortcuts: / focus, Up/Down navigate, Enter select, Esc clear/blur (zero animation)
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
          var copyValid = document.getElementById("rec-copy-valid");
          if (copyValid) copyValid.focus();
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
    RUNTIME_FAILURE_VALUE: RUNTIME_FAILURE_VALUE,
    RUNTIME_FAILURE_LABEL: RUNTIME_FAILURE_LABEL,
    normalizeRecipes: normalizeRecipes,
    collectTags: collectTags,
    collectErrorCodes: collectErrorCodes,
    searchRecipes: searchRecipes,
    parseHashState: parseHashState,
    serializeHashState: serializeHashState,
    renderDiffHtml: renderDiffHtml
  };
});
