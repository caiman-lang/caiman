/*
 * Copyright 2026 Caiman contributors
 * SPDX-License-Identifier: Apache-2.0
 *
 * Client-side Hoogle-style signature, effect, module, and core-contract search
 * over window.CAIMAN_INDEX (zero external dependencies, file:// compatible).
 */

(function (root) {
  "use strict";

  var KNOWN_MODES = {
    borrow: true,
    var: true,
    own: true,
    unique: true
  };

  var RESULTS_WINDOW = 200;

  function escapeHtml(text) {
    return String(text == null ? "" : text)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  function stripTypeArgs(typeStr) {
    var s = String(typeStr || "").trim();
    var idx = s.indexOf("[");
    return idx === -1 ? s : s.slice(0, idx).trim();
  }

  function normalizeWhitespace(s) {
    return String(s || "").replace(/\s+/g, " ").trim();
  }

  function splitTermsRespectingBrackets(str) {
    var terms = [];
    var current = "";
    var depth = 0;
    var s = String(str || "").trim();
    for (var i = 0; i < s.length; i++) {
      var ch = s[i];
      if (ch === "[") {
        depth++;
        current += ch;
      } else if (ch === "]") {
        if (depth > 0) depth--;
        current += ch;
      } else if (/\s/.test(ch) && depth === 0) {
        if (current.length > 0) {
          terms.push(current);
          current = "";
        }
      } else {
        current += ch;
      }
    }
    if (current.length > 0) {
      terms.push(current);
    }
    return terms;
  }

  function parseQuery(rawQuery) {
    var raw = normalizeWhitespace(rawQuery);
    if (!raw) {
      return { empty: true, raw: "", hasArrow: false, paramParts: [], retPart: "", terms: [] };
    }

    var arrowSource = raw.replace(/=>/g, "->");
    if (arrowSource.indexOf("->") !== -1) {
      var segments = arrowSource.split("->").map(function (seg) {
        return normalizeWhitespace(seg);
      });
      var retPart = segments[segments.length - 1] || "";
      var paramParts = segments.slice(0, segments.length - 1).filter(function (p) {
        return p.length > 0;
      });
      return {
        empty: false,
        raw: raw,
        hasArrow: true,
        paramParts: paramParts,
        retPart: retPart,
        normalizedLower: segments.filter(function (s) { return s.length > 0; }).join(" -> ").toLowerCase(),
        terms: []
      };
    }

    return {
      empty: false,
      raw: raw,
      hasArrow: false,
      paramParts: [],
      retPart: "",
      normalizedLower: raw.toLowerCase(),
      terms: splitTermsRespectingBrackets(raw)
    };
  }

  function buildIndex(caimanIndex) {
    var data = caimanIndex || {};
    var modules = Array.isArray(data.modules) ? data.modules : [];
    var symbols = Array.isArray(data.symbols) ? data.symbols : [];

    var moduleMap = Object.create(null);
    for (var m = 0; m < modules.length; m++) {
      moduleMap[modules[m].id] = modules[m];
    }

    var entries = new Array(symbols.length);
    for (var i = 0; i < symbols.length; i++) {
      var s = symbols[i];
      var ht = s.hoogle_tokens || {};
      var params = Array.isArray(s.params) ? s.params : [];
      var paramEntries = new Array(params.length);
      var paramTypesLower = new Array(params.length);
      var paramBaseLower = new Array(params.length);
      var modesSet = Object.create(null);

      for (var p = 0; p < params.length; p++) {
        var prm = params[p];
        var pType = String(prm.type || "");
        var pTypeLower = pType.toLowerCase();
        var pBaseLower = stripTypeArgs(pType).toLowerCase();
        var pModeLower = String(prm.mode || "").toLowerCase();
        if (pModeLower) modesSet[pModeLower] = true;
        paramEntries[p] = {
          name: prm.name || "",
          mode: pModeLower,
          typeLower: pTypeLower,
          baseLower: pBaseLower
        };
        paramTypesLower[p] = pTypeLower;
        paramBaseLower[p] = pBaseLower;
      }

      if (s.kind === "unique_type") {
        modesSet.unique = true;
      }
      if (Array.isArray(ht.modes)) {
        for (var hm = 0; hm < ht.modes.length; hm++) {
          var ml = String(ht.modes[hm] || "").toLowerCase();
          if (ml) modesSet[ml] = true;
        }
      }

      var retType = s.return_type || ht.return_type || "";
      var retTypeLower = String(retType).toLowerCase();
      var retBaseLower = stripTypeArgs(retType).toLowerCase();
      var dxEffects = Array.isArray(s.dx_effects) ? s.dx_effects : [];
      var dxSet = Object.create(null);
      for (var de = 0; de < dxEffects.length; de++) {
        dxSet[dxEffects[de]] = true;
      }

      var extraParts = [];
      if (Array.isArray(s.fields)) {
        for (var f = 0; f < s.fields.length; f++) {
          extraParts.push(s.fields[f].name + " " + s.fields[f].type);
        }
      }
      if (Array.isArray(s.variants)) {
        for (var v = 0; v < s.variants.length; v++) {
          var vr = s.variants[v];
          extraParts.push(vr.name + (Array.isArray(vr.payload) && vr.payload.length ? "(" + vr.payload.join(", ") + ")" : ""));
        }
      }
      if (Array.isArray(s.methods)) {
        for (var mt = 0; mt < s.methods.length; mt++) {
          extraParts.push(s.methods[mt]);
        }
      }
      if (s.closes) {
        extraParts.push("closes " + s.closes);
      }

      entries[i] = {
        raw: s,
        id: s.id,
        idLower: String(s.id || "").toLowerCase(),
        name: s.name || "",
        nameLower: String(s.name || "").toLowerCase(),
        kind: s.kind || "fn",
        moduleId: s.module_id || "",
        moduleLower: String(s.module_id || "").toLowerCase(),
        layerStr: s.layer === 1 ? "L1" : "L2",
        isInternal: Boolean(s.is_internal),
        sigLower: String(s.signature || "").toLowerCase(),
        sigNormLower: String(ht.sig_normalized || "").toLowerCase(),
        params: paramEntries,
        paramTypesLower: paramTypesLower,
        paramBaseLower: paramBaseLower,
        retTypeLower: retTypeLower,
        retBaseLower: retBaseLower,
        modesSet: modesSet,
        typeParamsLower: (Array.isArray(s.type_params) ? s.type_params.join(" ") : "").toLowerCase(),
        docLower: String(s.doc || "").toLowerCase(),
        coreIdLower: s.core && s.core.id ? String(s.core.id).toLowerCase() : "",
        keywordsLower: Array.isArray(ht.keywords) ? ht.keywords.map(function (k) { return String(k).toLowerCase(); }) : [],
        dxEffectsSet: dxSet,
        extraLower: extraParts.join(" ").toLowerCase()
      };
    }

    return {
      sourceCommit: data.source_commit || "",
      stats: data.stats || {},
      modules: modules,
      moduleMap: moduleMap,
      effectsTaxonomy: Array.isArray(data.effects_taxonomy) ? data.effects_taxonomy : [],
      entries: entries
    };
  }

  function matchParamToken(paramEntry, tokenRaw) {
    var tok = String(tokenRaw || "").toLowerCase();
    if (!tok) return 0;

    // Support compound "borrow Bytes" or "var Bytes" inside a single arrow slot
    var sub = tok.split(/\s+/);
    if (sub.length === 2 && KNOWN_MODES[sub[0]]) {
      if (paramEntry.mode !== sub[0]) return 0;
      var typeTok = sub[1];
      if (paramEntry.typeLower === typeTok) return 3;
      if (paramEntry.baseLower === typeTok) return 2;
      if (paramEntry.typeLower.indexOf(typeTok) !== -1) return 1;
      return 0;
    }

    if (KNOWN_MODES[tok] && paramEntry.mode === tok) {
      return 2;
    }
    if (paramEntry.typeLower === tok) return 3;
    if (paramEntry.baseLower === tok) return 2;
    if (paramEntry.typeLower.indexOf(tok) !== -1) return 1;
    return 0;
  }

  function scoreArrowQuery(entry, parsed) {
    if (entry.kind !== "fn") return 0;

    var score = 0;
    var retPart = parsed.retPart.toLowerCase();
    if (retPart) {
      if (entry.retTypeLower === retPart) {
        score += 1000;
      } else if (entry.retBaseLower === retPart) {
        score += 720;
      } else if (entry.retTypeLower.indexOf(retPart) !== -1) {
        score += 360;
      } else {
        return 0;
      }
    } else {
      score += 100;
    }

    var paramParts = parsed.paramParts;
    if (paramParts.length > 0) {
      if (entry.params.length === 0) {
        // 0-arg functions use normalized signature "Unit -> <ReturnType>"
        if (paramParts.length === 1 && paramParts[0].toLowerCase() === "unit") {
          score += 400 + 3 * 60 + 600;
        } else {
          return 0;
        }
      } else {
        if (entry.params.length < paramParts.length) return 0;

        // Try ordered subsequence match first
        var pIdx = 0;
        var orderedExactQuality = 0;
        var matchedOrdered = true;
        for (var q = 0; q < paramParts.length; q++) {
          var part = paramParts[q];
          var foundAt = -1;
          var quality = 0;
          for (var k = pIdx; k < entry.params.length; k++) {
            var mQual = matchParamToken(entry.params[k], part);
            if (mQual > 0) {
              foundAt = k;
              quality = mQual;
              break;
            }
          }
          if (foundAt === -1) {
            matchedOrdered = false;
            break;
          }
          orderedExactQuality += quality;
          pIdx = foundAt + 1;
        }

        if (matchedOrdered) {
          score += 400 + orderedExactQuality * 60;
          if (entry.params.length === paramParts.length) {
            score += 600;
          }
        } else {
          // Fallback: unordered subset of parameters
          var used = Object.create(null);
          var unorderedQuality = 0;
          for (var uq = 0; uq < paramParts.length; uq++) {
            var uPart = paramParts[uq];
            var uFound = -1;
            var uQual = 0;
            for (var uk = 0; uk < entry.params.length; uk++) {
              if (used[uk]) continue;
              var candQual = matchParamToken(entry.params[uk], uPart);
              if (candQual > 0) {
                uFound = uk;
                uQual = candQual;
                break;
              }
            }
            if (uFound === -1) return 0;
            used[uFound] = true;
            unorderedQuality += uQual;
          }
          score += 180 + unorderedQuality * 30;
        }
      }
    }

    if (parsed.normalizedLower && entry.sigNormLower === parsed.normalizedLower) {
      score += 2000;
    }

    if (!entry.isInternal) score += 5;
    return score;
  }

  function scoreTerm(entry, termRaw) {
    var t = termRaw.toLowerCase();
    var best = 0;

    if (entry.sigNormLower === t || entry.retTypeLower === t) {
      best = 920;
    } else {
      for (var i = 0; i < entry.paramTypesLower.length; i++) {
        if (entry.paramTypesLower[i] === t) {
          best = 900;
          break;
        }
      }
    }

    if (entry.nameLower === t && best < 860) {
      best = 860;
    } else if (entry.nameLower.indexOf(t) === 0 && best < 660) {
      best = 660;
    }

    if (best < 540) {
      if (entry.retBaseLower === t || entry.paramBaseLower.indexOf(t) !== -1) {
        best = 540;
      } else if (
        entry.retTypeLower.indexOf(t) !== -1 ||
        entry.typeParamsLower.indexOf(t) !== -1 ||
        entry.paramTypesLower.some(function (pt) { return pt.indexOf(t) !== -1; })
      ) {
        best = 480;
      }
    }

    if (best < 430 && KNOWN_MODES[t] && entry.modesSet[t]) {
      best = 430;
    }

    if (best < 360 && (entry.nameLower.indexOf(t) !== -1 || entry.idLower.indexOf(t) !== -1)) {
      best = 360;
    }

    if (best < 260 && entry.sigLower.indexOf(t) !== -1) {
      best = 260;
    }

    if (best < 220 && entry.moduleLower.indexOf(t) !== -1) {
      best = 220;
    }

    if (best < 180 && entry.coreIdLower.indexOf(t) !== -1) {
      best = 180;
    }

    if (best < 130 && (entry.docLower.indexOf(t) !== -1 || entry.extraLower.indexOf(t) !== -1)) {
      best = 130;
    }

    if (best === 0 && entry.keywordsLower.indexOf(t) !== -1) {
      best = 110;
    }

    return best;
  }

  function scoreEntry(entry, parsed) {
    if (parsed.empty) return 1;
    if (parsed.hasArrow) {
      return scoreArrowQuery(entry, parsed);
    }

    var total = 0;
    for (var i = 0; i < parsed.terms.length; i++) {
      var ts = scoreTerm(entry, parsed.terms[i]);
      if (ts === 0) return 0;
      total += ts;
    }
    if (!entry.isInternal) total += 5;
    return total;
  }

  function matchesFilters(entry, filters) {
    if (!filters.includeInternal && entry.isInternal) return false;
    if (filters.layer && filters.layer !== "All" && entry.layerStr !== filters.layer) return false;
    if (filters.module && filters.module !== "All" && entry.moduleId !== filters.module) return false;
    if (filters.kind && filters.kind !== "All" && entry.kind !== filters.kind) return false;

    if (filters.effects && filters.effects.length > 0) {
      for (var i = 0; i < filters.effects.length; i++) {
        if (!entry.dxEffectsSet[filters.effects[i]]) {
          return false;
        }
      }
    }
    return true;
  }

  function searchIndex(indexed, state) {
    var t0 = (typeof performance !== "undefined" && performance.now) ? performance.now() : Date.now();
    var parsed = parseQuery(state.q || "");
    var filters = {
      effects: Array.isArray(state.effects) ? state.effects : [],
      layer: state.layer || "All",
      module: state.module || "All",
      kind: state.kind || "All",
      includeInternal: Boolean(state.includeInternal)
    };

    var scored = [];
    var entries = indexed.entries;
    for (var i = 0; i < entries.length; i++) {
      var entry = entries[i];
      if (!matchesFilters(entry, filters)) continue;
      var score = scoreEntry(entry, parsed);
      if (score > 0) {
        scored.push({ entry: entry, score: score });
      }
    }

    if (!parsed.empty) {
      scored.sort(function (a, b) {
        if (b.score !== a.score) return b.score - a.score;
        if (a.entry.name.length !== b.entry.name.length) {
          return a.entry.name.length - b.entry.name.length;
        }
        return a.entry.id < b.entry.id ? -1 : (a.entry.id > b.entry.id ? 1 : 0);
      });
    }

    var t1 = (typeof performance !== "undefined" && performance.now) ? performance.now() : Date.now();
    return {
      results: scored.map(function (item) { return item.entry.raw; }),
      elapsedMs: Math.max(0.01, t1 - t0),
      parsed: parsed
    };
  }

  function effectBadgeClass(tag) {
    var key = String(tag || "").toLowerCase();
    switch (key) {
      case "pure": return "badge badge--pure";
      case "alloc": return "badge badge--alloc";
      case "file": return "badge badge--file";
      case "net": return "badge badge--net";
      case "clock": return "badge badge--clock";
      case "foreign": return "badge badge--foreign";
      case "spawn": return "badge badge--spawn";
      case "suspend": return "badge badge--suspend";
      case "rand": return "badge badge--rand";
      default: return "badge";
    }
  }

  function highlightSignatureHtml(sig) {
    var escaped = escapeHtml(sig);
    return escaped
      .replace(/\b(borrow|var|own|unique)\b/g, '<span class="mode-kw mode-kw--$1">$1</span>')
      .replace(/\b(with)\b(\s+)([A-Z][A-Za-z0-9_,\s\[\]]*)/g, '<span class="sig-kw">$1</span>$2<span class="sig-eff">$3</span>')
      .replace(/\b(fn|pub|struct|enum|trait|sealed|resource|type|closes)\b/g, '<span class="sig-kw">$1</span>');
  }

  function parseHashState(hashStr) {
    var clean = String(hashStr || "").replace(/^#/, "");
    var params = new URLSearchParams(clean);
    var effStr = params.get("eff") || "";
    var effects = effStr
      ? effStr.split(",").map(function (s) { return s.trim(); }).filter(Boolean)
      : [];
    return {
      q: params.get("q") || "",
      effects: effects,
      module: params.get("mod") || "All",
      layer: params.get("layer") || "All",
      kind: params.get("kind") || "All",
      includeInternal: params.get("internal") === "1",
      sym: params.get("sym") || ""
    };
  }

  function serializeHashState(state) {
    var params = new URLSearchParams();
    if (state.q) params.set("q", state.q);
    if (state.effects && state.effects.length > 0) params.set("eff", state.effects.join(","));
    if (state.module && state.module !== "All") params.set("mod", state.module);
    if (state.layer && state.layer !== "All") params.set("layer", state.layer);
    if (state.kind && state.kind !== "All") params.set("kind", state.kind);
    if (state.includeInternal) params.set("internal", "1");
    if (state.sym) params.set("sym", state.sym);
    var out = params.toString();
    return out ? "#" + out : "";
  }

  // Export engine for Node verification tests
  if (typeof module !== "undefined" && module.exports) {
    module.exports = {
      buildIndex: buildIndex,
      parseQuery: parseQuery,
      searchIndex: searchIndex,
      parseHashState: parseHashState,
      serializeHashState: serializeHashState,
      stripTypeArgs: stripTypeArgs
    };
  }

  // Browser UI bootstrap
  if (typeof document === "undefined" || typeof window === "undefined") {
    return;
  }

  function copyText(text, btn) {
    function markCopied() {
      if (!btn) return;
      var orig = btn.getAttribute("data-orig-label") || btn.textContent;
      btn.setAttribute("data-orig-label", orig);
      btn.textContent = "Copied";
      btn.setAttribute("data-copied", "true");
      window.setTimeout(function () {
        btn.textContent = orig;
        btn.removeAttribute("data-copied");
      }, 1400);
    }
    if (navigator.clipboard && navigator.clipboard.writeText) {
      navigator.clipboard.writeText(text).then(markCopied, function () {
        fallbackCopy(text, markCopied);
      });
    } else {
      fallbackCopy(text, markCopied);
    }
  }

  function fallbackCopy(text, onDone) {
    var ta = document.createElement("textarea");
    ta.value = text;
    ta.setAttribute("readonly", "");
    ta.style.position = "fixed";
    ta.style.left = "-9999px";
    document.body.appendChild(ta);
    ta.select();
    try {
      document.execCommand("copy");
      onDone();
    } finally {
      document.body.removeChild(ta);
    }
  }

  function initBrowserExplorer() {
    var rawIndex = root.CAIMAN_INDEX;
    var resultsEl = document.getElementById("stdlib-results");
    var detailEl = document.getElementById("stdlib-detail");
    var searchInput = document.getElementById("stdlib-query");
    var moduleSelect = document.getElementById("filter-module");
    var layerSelect = document.getElementById("filter-layer");
    var kindSelect = document.getElementById("filter-kind");
    var internalToggle = document.getElementById("filter-internal");
    var effectPillsWrap = document.getElementById("effect-pills");
    var statusEl = document.getElementById("search-status");
    var timingEl = document.getElementById("search-timing");
    var clearBtn = document.getElementById("clear-filters-btn");

    if (!rawIndex || !resultsEl || !detailEl || !searchInput) {
      if (detailEl && !rawIndex) {
        detailEl.innerHTML = '<div class="empty-state"><strong>Index missing:</strong> <code>window.CAIMAN_INDEX</code> was not loaded. Run <code>python3 site/scripts/extract_index.py</code> to generate <code>site/data/caiman-index.js</code>.</div>';
      }
      return;
    }

    var indexed = buildIndex(rawIndex);
    var state = parseHashState(window.location.hash);
    var currentMatches = [];
    var activeIndex = 0;
    var showAllMatches = false;

    // Populate header stat pill if present
    var headerStatsEl = document.getElementById("stdlib-header-stats");
    if (headerStatsEl && indexed.stats) {
      headerStatsEl.textContent =
        (indexed.stats.module_count || indexed.modules.length) + " modules · " +
        (indexed.stats.symbol_count || indexed.entries.length).toLocaleString("en-US") + " symbols (" +
        (indexed.stats.function_count || 0).toLocaleString("en-US") + " fn, " +
        (indexed.stats.type_count || 0) + " types)";
    }

    // Populate module selector dynamically from window.CAIMAN_INDEX.modules
    if (moduleSelect) {
      var modOpts = ['<option value="All">All ' + indexed.modules.length + " modules</option>"];
      for (var m = 0; m < indexed.modules.length; m++) {
        var mod = indexed.modules[m];
        modOpts.push(
          '<option value="' + escapeHtml(mod.id) + '">' +
          escapeHtml(mod.id) + " (L" + mod.layer + ", " + mod.symbol_count + ")" +
          "</option>"
        );
      }
      moduleSelect.innerHTML = modOpts.join("");
    }

    function syncControlsFromState() {
      searchInput.value = state.q;
      if (moduleSelect) moduleSelect.value = state.module;
      if (layerSelect) layerSelect.value = state.layer;
      if (kindSelect) kindSelect.value = state.kind;
      if (internalToggle) internalToggle.checked = state.includeInternal;

      if (effectPillsWrap) {
        var pills = effectPillsWrap.querySelectorAll("[data-effect]");
        for (var i = 0; i < pills.length; i++) {
          var eff = pills[i].getAttribute("data-effect");
          var pressed = state.effects.indexOf(eff) !== -1;
          pills[i].setAttribute("aria-pressed", pressed ? "true" : "false");
        }
      }
    }

    function syncHashFromState() {
      var nextHash = serializeHashState(state);
      var target = nextHash || window.location.pathname + window.location.search;
      if (window.location.hash !== nextHash) {
        try {
          window.history.replaceState(null, "", target);
        } catch (_err) {
          // Fallback if file:// restricts replaceState in an embedded webview
          window.location.hash = nextHash;
        }
      }
    }

    function renderDetail(sym) {
      if (!sym) {
        var qLower = (state.q || "").trim().toLowerCase();
        var arenaHint = "";
        if (qLower.indexOf("arena") !== -1) {
          arenaHint =
            '<p style="margin-top:10px;">In Caiman, <code>arena a budget N { ... }</code> is a built-in language region construct rather than a <code>std/</code> library type. ' +
            'See <a href="index.html">Overview (Arenas Without Lifetimes)</a> or inspect <code>E0201</code>&ndash;<code>E0205</code> in the ' +
            '<a href="errors.html#q=Arena&amp;family=Regions%2FArenas">Error Explorer</a>.</p>';
        }
        detailEl.innerHTML =
          '<div class="empty-state">' +
          "<strong>No matching <code>std/</code> symbol selected.</strong>" +
          (arenaHint || '<p style="margin-top:8px;">Adjust your Hoogle query, effect filter, or enable <em>Include internal _ helpers</em>.</p>') +
          "</div>";
        return;
      }

      var mod = indexed.moduleMap[sym.module_id] || null;
      var layerBadge = sym.layer === 1 ? "L1" : "L2";
      var dxBadges = (sym.dx_effects || []).map(function (eff) {
        return '<span class="' + effectBadgeClass(eff) + '">' + escapeHtml(eff) + "</span>";
      }).join("");

      var visBadges = [];
      visBadges.push('<span class="badge badge--layer">' + layerBadge + "</span>");
      visBadges.push('<span class="badge">' + escapeHtml(sym.kind) + "</span>");
      if (sym.in_manifest_exposes && !sym.is_internal) {
        visBadges.push('<span class="badge badge--pure">exported</span>');
      }
      if (sym.is_opaque) {
        visBadges.push('<span class="badge badge--alloc">opaque</span>');
      }
      if (sym.is_internal) {
        visBadges.push('<span class="badge badge--warning">internal</span>');
      }

      var rawEffHtml = (sym.raw_effects && sym.raw_effects.length > 0)
        ? sym.raw_effects.map(function (r) { return "<code>" + escapeHtml(r) + "</code>"; }).join(" ")
        : '<span class="muted-note">none (no explicit <code>with</code> clause)</span>';

      var paramsHtml = "";
      if (sym.kind === "fn") {
        if (sym.params && sym.params.length > 0) {
          var paramRows = sym.params.map(function (p) {
            var modeClass = "badge badge--mode mode-badge--" + escapeHtml(p.mode || "own");
            var rawNote = p.raw_mode ? " (written: <code>" + escapeHtml(p.raw_mode) + "</code>)" : " (default)";
            return (
              "<tr>" +
              "<td><code>" + escapeHtml(p.name) + "</code></td>" +
              '<td><span class="' + modeClass + '">' + escapeHtml(p.mode || "own") + "</span>" + rawNote + "</td>" +
              "<td><code>" + escapeHtml(p.type) + "</code></td>" +
              "</tr>"
            );
          }).join("");
          paramsHtml =
            '<div class="detail-block">' +
            '<div class="detail-label">Parameters &amp; Ownership Modes</div>' +
            '<div class="table-wrap"><table class="data-table"><thead><tr><th>Param</th><th>Mode</th><th>Type</th></tr></thead><tbody>' +
            paramRows +
            "</tbody></table></div>" +
            "</div>";
        } else {
          paramsHtml = '<div class="detail-block"><div class="detail-label">Parameters</div><p class="muted-note">Zero-argument function (<code>Unit -&gt; ' + escapeHtml(sym.return_type || "Unit") + "</code>).</p></div>";
        }
      }

      var structOrTypeHtml = "";
      if (sym.fields && sym.fields.length > 0) {
        var fRows = sym.fields.map(function (f) {
          return "<tr><td><code>" + escapeHtml(f.name) + "</code></td><td><code>" + escapeHtml(f.type) + "</code></td><td>" + (f.mode ? '<span class="badge badge--mode">' + escapeHtml(f.mode) + "</span>" : "&mdash;") + "</td></tr>";
        }).join("");
        structOrTypeHtml +=
          '<div class="detail-block"><div class="detail-label">Fields</div>' +
          '<div class="table-wrap"><table class="data-table"><thead><tr><th>Field</th><th>Type</th><th>Mode</th></tr></thead><tbody>' + fRows + "</tbody></table></div></div>";
      }
      if (sym.variants && sym.variants.length > 0) {
        var vItems = sym.variants.map(function (v) {
          var payload = (v.payload && v.payload.length > 0) ? "(" + v.payload.join(", ") + ")" : "";
          return "<li><code>" + escapeHtml(v.name + payload) + "</code></li>";
        }).join("");
        structOrTypeHtml +=
          '<div class="detail-block"><div class="detail-label">Enum Variants</div><ul class="compact-list">' + vItems + "</ul></div>";
      }
      if (sym.methods && sym.methods.length > 0) {
        var mItems = sym.methods.map(function (mt) {
          return "<li><code>" + escapeHtml(mt) + "</code></li>";
        }).join("");
        structOrTypeHtml +=
          '<div class="detail-block"><div class="detail-label">Trait Methods</div><ul class="compact-list">' + mItems + "</ul></div>";
      }
      if (sym.closes) {
        structOrTypeHtml +=
          '<div class="detail-block"><div class="detail-label">Resource Closing Error</div><p><code>closes ' + escapeHtml(sym.closes) + "</code></p></div>";
      }

      var docSourceLabel = sym.doc_source === "triple_slash"
        ? "/// doc comment"
        : (sym.doc_source === "leading_comment" ? "// leading comment" : "none");
      var docHtml = sym.doc
        ? '<p class="detail-doc">' + escapeHtml(sym.doc) + "</p>"
        : '<p class="muted-note">No leading doc comment in source (<code>doc_source: none</code>).</p>';

      var coreHtml = "";
      if (sym.core) {
        var c = sym.core;
        coreHtml =
          '<div class="table-wrap"><table class="data-table"><thead><tr><th>core: id</th><th>cost</th><th>alloc</th><th>syscalls</th><th>hot</th><th>tests</th></tr></thead><tbody>' +
          "<tr>" +
          "<td><code>" + escapeHtml(c.id) + "</code></td>" +
          "<td><code>" + escapeHtml(c.cost) + "</code></td>" +
          "<td><code>" + escapeHtml(c.alloc) + "</code></td>" +
          '<td class="tabular">' + escapeHtml(c.syscalls) + "</td>" +
          "<td><code>" + escapeHtml(c.hot) + "</code></td>" +
          '<td class="tabular">' + escapeHtml(c.tests_count) + (c.test_kinds && c.test_kinds.length ? " (" + escapeHtml(c.test_kinds.join(", ")) + ")" : "") + "</td>" +
          "</tr>" +
          (c.tune ? '<tr><td colspan="6"><strong>tune:</strong> ' + escapeHtml(c.tune) + "</td></tr>" : "") +
          "</tbody></table></div>";
      } else {
        coreHtml = '<p class="muted-note">No <code>// core:</code> contract entry in <code>CORE_MAP.json</code> for this symbol.</p>';
      }

      var examplesHtml = "";
      if (sym.examples && sym.examples.length > 0) {
        examplesHtml = sym.examples.map(function (ex) {
          var rowsText = Array.isArray(ex.rows) ? ex.rows.join("\n") : String(ex.rows || "");
          return (
            '<div class="code-block">' +
            '<div class="code-block__header"><span class="code-block__lang">examples (' + escapeHtml(ex.source || "inline") + ")</span></div>" +
            "<pre><code>" + escapeHtml(rowsText) + "</code></pre>" +
            "</div>"
          );
        }).join("");
      } else {
        examplesHtml = '<p class="muted-note">No inline <code>examples</code> block in <code>std/</code> yet for this symbol (verified via <code>caiman-proto doc</code>).</p>';
      }

      var foreignHtml = "";
      if (mod && Array.isArray(mod.foreign_libs) && mod.foreign_libs.length > 0) {
        foreignHtml =
          '<div class="detail-meta-item"><span>Foreign FFI</span><code>' +
          mod.foreign_libs.map(function (fl) {
            return escapeHtml(fl.name + " (" + (fl.header || "") + "; -l" + (fl.link || []).join(",") + ")");
          }).join(", ") +
          "</code></div>";
      }

      var coreBtnHtml = sym.core
        ? '<button class="copy-btn" type="button" id="copy-core-btn">Copy core: ID</button>'
        : "";

      detailEl.innerHTML =
        '<div class="detail-header">' +
          '<div class="detail-title-wrap">' +
            '<h2 class="detail-title"><code>' + escapeHtml(sym.name) + "</code></h2>" +
            '<div class="detail-id mono">' + escapeHtml(sym.id) + "</div>" +
          "</div>" +
          '<div class="detail-actions">' +
            '<button class="copy-btn" type="button" id="copy-sig-btn">Copy signature</button>' +
            coreBtnHtml +
            '<button class="copy-btn" type="button" id="copy-link-btn">Copy link</button>' +
          "</div>" +
        "</div>" +
        '<div class="badge-row">' + dxBadges + visBadges.join("") + "</div>" +
        '<div class="code-block">' +
          '<div class="code-block__header">' +
            '<span class="code-block__lang">' + escapeHtml(sym.file + ":" + sym.line) + "</span>" +
            '<span class="code-block__lang mono">' + escapeHtml((sym.hoogle_tokens && sym.hoogle_tokens.sig_normalized) || "") + "</span>" +
          "</div>" +
          '<pre><code id="detail-sig-code">' + highlightSignatureHtml(sym.signature) + "</code></pre>" +
        "</div>" +
        '<div class="detail-meta-grid">' +
          '<div class="detail-meta-item"><span>Module</span><code>' + escapeHtml(sym.module_id) + "</code></div>" +
          '<div class="detail-meta-item"><span>Package &amp; Layer</span><code>' + escapeHtml(sym.package) + " &middot; " + escapeHtml(mod ? mod.dx_layer : layerBadge) + "</code></div>" +
          '<div class="detail-meta-item"><span>Source Location</span><code>' + escapeHtml(sym.file + ":" + sym.line) + "</code></div>" +
          '<div class="detail-meta-item"><span>Visibility</span><code>exposes:' + sym.in_manifest_exposes + " opaque:" + sym.is_opaque + " internal:" + sym.is_internal + "</code></div>" +
          '<div class="detail-meta-item"><span>Compiler <code>with</code> Effects</span><span>' + rawEffHtml + "</span></div>" +
          foreignHtml +
        "</div>" +
        '<div class="detail-block">' +
          '<div class="detail-label">Documentation <span class="badge">' + escapeHtml(docSourceLabel) + "</span></div>" +
          docHtml +
        "</div>" +
        paramsHtml +
        structOrTypeHtml +
        '<div class="detail-block">' +
          '<div class="detail-label"><code>// core:</code> Cost &amp; Allocation Contract</div>' +
          coreHtml +
        "</div>" +
        '<div class="detail-block">' +
          '<div class="detail-label"><code>examples</code> Blocks</div>' +
          examplesHtml +
        "</div>";

      var copySigBtn = document.getElementById("copy-sig-btn");
      if (copySigBtn) {
        copySigBtn.addEventListener("click", function () {
          copyText(sym.signature, copySigBtn);
        });
      }
      var copyCoreBtn = document.getElementById("copy-core-btn");
      if (copyCoreBtn && sym.core) {
        copyCoreBtn.addEventListener("click", function () {
          copyText(sym.core.id, copyCoreBtn);
        });
      }
      var copyLinkBtn = document.getElementById("copy-link-btn");
      if (copyLinkBtn) {
        copyLinkBtn.addEventListener("click", function () {
          state.sym = sym.id;
          syncHashFromState();
          copyText(window.location.href, copyLinkBtn);
        });
      }
    }

    function setActiveIndex(nextIdx, scrollIntoView) {
      if (currentMatches.length === 0) {
        activeIndex = -1;
        renderDetail(null);
        return;
      }
      var clamped = Math.max(0, Math.min(nextIdx, currentMatches.length - 1));
      if (clamped >= RESULTS_WINDOW && !showAllMatches) {
        showAllMatches = true;
        renderResultsList();
      }
      activeIndex = clamped;

      var rows = resultsEl.querySelectorAll(".result-row");
      for (var i = 0; i < rows.length; i++) {
        var isTarget = i === activeIndex;
        rows[i].setAttribute("data-active", isTarget ? "true" : "false");
        rows[i].setAttribute("aria-selected", isTarget ? "true" : "false");
        if (isTarget && scrollIntoView) {
          rows[i].scrollIntoView({ block: "nearest" });
        }
      }

      var activeSym = currentMatches[activeIndex];
      state.sym = activeSym ? activeSym.id : "";
      syncHashFromState();
      renderDetail(activeSym);
    }

    function renderResultsList() {
      if (currentMatches.length === 0) {
        var qLower = (state.q || "").trim().toLowerCase();
        var msg = qLower.indexOf("arena") !== -1
          ? "No <code>std/</code> symbols match <code>Arena</code> (built-in keyword <code>arena a budget N { ... }</code>)."
          : "No symbols match the current query and filters.";
        resultsEl.innerHTML = '<div class="empty-state" style="border:0;">' + msg + "</div>";
        renderDetail(null);
        return;
      }

      var limit = showAllMatches ? currentMatches.length : Math.min(currentMatches.length, RESULTS_WINDOW);
      var chunks = new Array(limit);
      for (var i = 0; i < limit; i++) {
        var s = currentMatches[i];
        var isActive = i === activeIndex;
        var effTags = (s.dx_effects || []).map(function (eff) {
          return '<span class="' + effectBadgeClass(eff) + '">' + escapeHtml(eff) + "</span>";
        }).join("");
        var coreChip = s.core
          ? '<span class="badge tabular" title="CORE_MAP cost / alloc">' + escapeHtml(s.core.cost) + " &middot; alloc:" + escapeHtml(s.core.alloc) + "</span>"
          : "";
        var internalChip = s.is_internal ? '<span class="badge badge--warning">_</span>' : "";
        chunks[i] =
          '<button type="button" class="result-row" role="option" data-idx="' + i + '" data-active="' + (isActive ? "true" : "false") + '" aria-selected="' + (isActive ? "true" : "false") + '">' +
            '<div class="result-row__top">' +
              '<span class="result-row__name">' + escapeHtml(s.name) + "</span>" +
              '<span class="card__meta">' + escapeHtml(s.module_id) + ":" + s.line + "</span>" +
            "</div>" +
            '<div class="result-row__sig">' + escapeHtml(s.signature) + "</div>" +
            '<div class="badge-row">' + effTags + coreChip + internalChip + "</div>" +
          "</button>";
      }

      var html = chunks.join("");
      if (!showAllMatches && currentMatches.length > RESULTS_WINDOW) {
        html +=
          '<div class="results-more-bar">' +
          '<button type="button" class="btn btn--secondary btn--sm" id="show-all-results-btn">Show all ' +
          currentMatches.length.toLocaleString("en-US") +
          " matches (showing first " + RESULTS_WINDOW + ")</button></div>";
      }
      resultsEl.innerHTML = html;

      var moreBtn = document.getElementById("show-all-results-btn");
      if (moreBtn) {
        moreBtn.addEventListener("click", function () {
          showAllMatches = true;
          renderResultsList();
        });
      }
    }

    function runSearch(preserveSymSelection) {
      var res = searchIndex(indexed, state);
      currentMatches = res.results;
      showAllMatches = false;

      if (preserveSymSelection && state.sym) {
        var foundIdx = -1;
        for (var i = 0; i < currentMatches.length; i++) {
          if (currentMatches[i].id === state.sym) {
            foundIdx = i;
            break;
          }
        }
        activeIndex = foundIdx !== -1 ? foundIdx : 0;
        if (activeIndex >= RESULTS_WINDOW) showAllMatches = true;
      } else {
        activeIndex = 0;
      }

      if (statusEl) {
        var scopeLabel = state.includeInternal ? "all symbols" : "public surface";
        statusEl.textContent =
          currentMatches.length.toLocaleString("en-US") + " matches (" + scopeLabel + ")";
      }
      if (timingEl) {
        timingEl.textContent = res.elapsedMs.toFixed(2) + " ms";
      }

      renderResultsList();
      if (currentMatches.length > 0) {
        var selected = currentMatches[activeIndex] || currentMatches[0];
        if (!preserveSymSelection) {
          state.sym = selected ? selected.id : "";
        }
        renderDetail(selected);
      } else {
        state.sym = "";
        renderDetail(null);
      }
      syncHashFromState();
    }

    // Event bindings
    searchInput.addEventListener("input", function () {
      state.q = searchInput.value;
      runSearch(false);
    });

    if (moduleSelect) {
      moduleSelect.addEventListener("change", function () {
        state.module = moduleSelect.value;
        runSearch(false);
      });
    }

    if (layerSelect) {
      layerSelect.addEventListener("change", function () {
        state.layer = layerSelect.value;
        runSearch(false);
      });
    }

    if (kindSelect) {
      kindSelect.addEventListener("change", function () {
        state.kind = kindSelect.value;
        runSearch(false);
      });
    }

    if (internalToggle) {
      internalToggle.addEventListener("change", function () {
        state.includeInternal = internalToggle.checked;
        runSearch(true);
      });
    }

    if (effectPillsWrap) {
      effectPillsWrap.addEventListener("click", function (e) {
        var btn = e.target.closest("[data-effect]");
        if (!btn) return;
        var eff = btn.getAttribute("data-effect");
        var idx = state.effects.indexOf(eff);
        if (idx === -1) {
          state.effects.push(eff);
        } else {
          state.effects.splice(idx, 1);
        }
        btn.setAttribute("aria-pressed", idx === -1 ? "true" : "false");
        runSearch(false);
      });
    }

    document.querySelectorAll("[data-quick-query]").forEach(function (pill) {
      pill.addEventListener("click", function () {
        var q = pill.getAttribute("data-quick-query") || "";
        state.q = q;
        searchInput.value = q;
        searchInput.focus();
        runSearch(false);
      });
    });

    if (clearBtn) {
      clearBtn.addEventListener("click", function () {
        state = {
          q: "",
          effects: [],
          module: "All",
          layer: "All",
          kind: "All",
          includeInternal: false,
          sym: ""
        };
        syncControlsFromState();
        runSearch(false);
      });
    }

    resultsEl.addEventListener("click", function (e) {
      var row = e.target.closest(".result-row");
      if (!row) return;
      var idx = parseInt(row.getAttribute("data-idx"), 10);
      if (!isNaN(idx)) {
        setActiveIndex(idx, false);
      }
    });

    // Instant zero-animation keyboard shortcuts: /, ArrowUp, ArrowDown, Enter, Esc
    document.addEventListener("keydown", function (e) {
      var tag = document.activeElement ? document.activeElement.tagName : "";
      var inTextField = tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT";

      if (e.key === "/" && !inTextField && !e.metaKey && !e.ctrlKey && !e.altKey) {
        e.preventDefault();
        searchInput.focus();
        searchInput.select();
        return;
      }

      if (e.key === "Escape") {
        if (document.activeElement === searchInput) {
          if (searchInput.value) {
            e.preventDefault();
            state.q = "";
            searchInput.value = "";
            runSearch(false);
          } else {
            searchInput.blur();
          }
        }
        return;
      }

      if ((e.key === "ArrowDown" || e.key === "ArrowUp") && (document.activeElement === searchInput || resultsEl.contains(document.activeElement) || !inTextField)) {
        if (currentMatches.length === 0) return;
        e.preventDefault();
        var delta = e.key === "ArrowDown" ? 1 : -1;
        setActiveIndex(activeIndex + delta, true);
        return;
      }

      if (e.key === "Enter" && document.activeElement === searchInput && currentMatches.length > 0) {
        e.preventDefault();
        var sigBtn = document.getElementById("copy-sig-btn");
        if (sigBtn) sigBtn.focus();
      }
    });

    window.addEventListener("hashchange", function () {
      state = parseHashState(window.location.hash);
      syncControlsFromState();
      runSearch(true);
    });

    syncControlsFromState();
    runSearch(true);
  }

  initBrowserExplorer();
})(typeof window !== "undefined" ? window : globalThis);
