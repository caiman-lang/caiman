# Architecture rules: clean-code and modularity checks, and whether to enforce design patterns

Status: draft
Area: language design
Covers: docs/spec/PACKAGES.md, prototype/src/pkg.rs, caiman-lint.toml, prototype/src/main.rs, prototype/src/checker.rs, prototype/src/types.rs, prototype/src/mono.rs, prototype/src/lint_size.rs, prototype/src/allocs.rs

Section 7 (rule-pack language, fact inventory, measured cost, first patterns, diagnostic routing, package memory statement) was added by lane 173 and is decided by DECISIONS 116.173; sections 1 to 6 are unchanged.

Date 2026-10-12. Design and research pass (Fable, owner permission 40.5); nothing here is decided. Builds on DECISIONS 103.4 (contexts), 103.11 (platform layer), 103.26 (identity features), 103.28 (traits), 103.35 (size guards), 76.2 (registry), ARCHITECTURE G3 to G6, PRD 6.11, docs/design/SIMPLICITY_DOCTRINE.md, lane 018 (done), lane 047 (queued). Numbers marked *measured* were taken from the repo or from running `caiman-proto` today. Prior art comes from a web pass on 2026-10-12 (abstracts and docs, URLs given) or is marked (memory, unverified). The owner's addition (a catalogue of 40 or more patterns, with a fair hearing of enforcement) is section 2E; it pushes the file past the 4,500-word target set for the original brief.

**The short answer.** Add modularity rules and a few clean-code lints, all as manifest configuration with zero new keywords. Do not enforce GoF patterns: most of them are not patterns in Caiman, they are an `enum`, a `match`, a function value, a trait or a channel, and the ones that remain (Observer, Singleton) are the ones with the worst evidence. What is worth checking is architectural: dependency direction, effect isolation ("no I/O in the domain"), type opacity (value objects), identity-only references (aggregates) and purity of named functions (`apply`, queries). These are five rule primitives; a "pattern" in the manifest is a named bundle of them that the compiler reports on. Opt-in only; mandatory enforcement would reproduce Java-enterprise code and break the simplicity doctrine.

## 1. Prior art and evidence

### 1.1 Architecture rule tools (web pass, 2026-10-12)

| Tool | Rules it expresses | Declared as | Precedent to take |
|---|---|---|---|
| ArchUnit (Java) | layers, onion, slices free of cycles, naming, PlantUML conformance; `FreezingArchRule` keeps old violations and reports only new ones | fluent Java DSL in tests | the freeze is a baseline ratchet; cycle detection capped (`maxNumberToDetect` 100). https://www.archunit.org/userguide/html/000_Index.html |
| Deptrac (PHP) | layers from collectors, allowlist ruleset, "uncovered" classes | YAML | layers as named sets over paths. https://github.com/deptrac/deptrac/blob/main/docs/index.md |
| NDepend (.NET) | any query over the code model, size and dependency predicates | CQLinq | rules as queries over a facts graph; commercial |
| SonarQube architecture as code (2025, beta, Cloud) | intended architecture as an allowlist; deviations are issues in the quality gate | YAML or JSON | https://www.sonarsource.com/blog/introducing-architecture-as-code-in-sonarqube |
| Go | `internal/` enforced by the go command (directory-tree based, no named allowlist); import cycles banned by the spec; `go vet` finds likely bugs only, no size or layer rules | directory layout | the smallest thing that works. https://go.dev/doc/go1.4#internalpackages, https://pkg.go.dev/cmd/vet |
| JPMS | `requires`, `requires transitive`, `exports`, qualified `exports ... to`, `opens`; self-dependency is a compile error | `module-info.java` | qualified exports (expose X only to Y). https://docs.oracle.com/javase/specs/jls/se21/html/jls-7.html#jls-7.7 |
| Rust | `pub(crate)`, `pub(super)`, `pub(in path)`; `#![deny(...)]`; Clippy thresholds cognitive 25, lines 100, args 7; `cognitive_complexity` demoted to the restriction group (allowed by default) | attributes, `clippy.toml` | lint levels in the compiler itself; Clippy moved away from cognitive complexity. https://doc.rust-lang.org/clippy/lint_configuration.html |
| Dart DCM | banned imports, banned types, max imports, path regexes; misses transitive types | `analysis_options.yaml` | https://dcm.dev/docs/guides/advanced-architecture-rules-guide/ |
| Kotlin: Konsist, detekt | Konsist `assertArchitecture { Layer(..) }` in tests (pre-1.0); detekt LongMethod 60, LongParameterList 5/6, CyclomaticComplexMethod 14, NestedBlockDepth 4, LargeClass 600 | tests, YAML | defaults disagree with Clippy by 2x. https://detekt.dev/docs/rules/complexity |
| Elixir `boundary` | call another boundary only if it is in `deps` and the module is in `exports`; `dirty_xrefs` tolerates existing violations | `use Boundary, deps:, exports:` | closest to Caiman's manifest; dirty_xrefs is a ratchet. https://boundary.hexdocs.pm/Boundary.html |
| Python import-linter | `forbidden`, `protected`, `layers`, `independence`, `acyclic_siblings` (v2.6, 2025-11) | `.importlinter` / `pyproject.toml` | contract types as a closed vocabulary. https://import-linter.readthedocs.io/en/stable/contract_types/ |
| TypeScript: eslint-plugin-boundaries, dependency-cruiser | element types by pattern, allow/disallow matrix; `forbidden`/`allowed`/`required` with `circular`, `orphan`, `reachable`, `moreUnstable` | JS config | https://github.com/sverweij/dependency-cruiser/blob/main/doc/rules-reference.md |
| Nx, Bazel | tag-based `depConstraints`; `visibility` with `package_group`, private by default | JSON, BUILD | tags over paths. https://bazel.build/concepts/visibility |

Pattern: every mainstream tool enforces dependency direction, cycles and visibility; most add a ratchet; almost none enforce size, and none enforces a behavioural pattern. The pattern-declaration systems (LePUS3 and Class-Z at Essex, Lovatt's Pattern Enforcing Compiler 2005, DPML 2002, Sabo and Porubän's annotation checker 2009) stayed academic with no adoption trace after about 2011 (https://repository.essex.ac.uk/9223/, https://crpit.scem.westernsydney.edu.au/abstracts/CRPITV43Lovatt.html). Hannemann and Kiczales 2002 reimplemented the 23 GoF patterns in AspectJ and improved modularity in 17, which is an implementation study, not a checker (https://www.cs.ubc.ca/labs/spl/papers/2002/oopsla02-patterns.pdf).

### 1.2 Which structural metrics predict anything

| Metric | Evidence | Strength |
|---|---|---|
| Class size (LOC) as a confound | El Emam et al. 2001: 24 OO metrics associated with faults until class size was controlled, none after; Zhou et al. 2009/2014 confirm on Eclipse | strong, replicated |
| Cyclomatic complexity vs LOC | Landman, Serebrenik, Vinju 2014/2016 on 17.6M Java methods: R² about 0.40 per method; the famous strong correlation appears only when aggregating | strong (that it adds little over size) |
| Coupling (CBO, fan-in/out) | Basili 1996, Subramanyam and Krishnan 2003 significant after size control; a 2023 study ranks CBO last | moderate, mixed |
| Cohesion (LCOM) | Sharma et al. 2020: LCOM variants perform poorly against developer ratings on 261 repos; no meta-analysis showing fault prediction | weak |
| Cognitive complexity (Sonar 2017) | Muñoz Barón, Wyrich, Wagner 2020 meta-analysis (427 snippets): correlates with comprehension time and ratings; correctness mixed; a 2025 replication finds no link | weak to moderate |
| Martin's instability and abstractness, distance from the main sequence | no empirical validation found | none (heuristic) |
| Cyclic dependencies | Oyetoyan, Cruzes, Conradi 2013: most defects sit in components in or depending on cycles (six applications, size not controlled) | moderate, observational |
| God classes and smells | Khomh 2012 and Palomba 2018: smelly classes more change- and fault-prone; Olbrich 2010 and Sjøberg 2013: effect disappears after size normalisation | conflicting |
| Function length | Hatton 1997 U-curve, since disavowed by its author; no 2015-2025 large study giving an optimal length | weak |

Reading: size explains most of what the other numbers explain; cycle bans have the best support; nothing validates a specific threshold. So caps are hygiene with a ratchet (103.35 already says so), cycles are an error (E1503 already is), and LCOM and I/A/D are not worth a lint.

### 1.3 Design patterns in practice

Norvig 1996: 16 of 23 GoF patterns are invisible or simpler with first-class functions and dynamic types (https://norvig.com/design-patterns/). Quality studies are thin: Vokáč 2004 (500 KLOC C++) found pattern classes at 63 to 154 percent of the average defect rate, with Observer and Singleton in the complex code; Prechelt 2001 and replications: patterns pay when the anticipated change happens and cost complexity when it does not; Zhang and Budgen 2012: Composite and Observer generally useful, Visitor and Singleton controversial, no firm support for any claim. No peer-reviewed study shows that declaring or enforcing patterns improves outcomes. What survives in practice is structural: ports and adapters (Cockburn 2005), repository, anti-corruption layer, aggregates and value objects (Evans, Vernon 2011), statecharts (Harel 1987). These are dependency, effect and type-shape facts, which a compiler can see.

## 2. Catalogue of candidate checks

Cost classes: **S** syntactic (one AST pass, per file, cacheable by file hash); **G** package-graph (facts from `--emit-contexts`, tens of nodes); **E** effect or ownership based (the checker already infers effects per function; the rule is a set comparison); **T** type-structure (walk the types of exposed items); **W** whole-program (needs every dependent package). Levels: allow / warn / deny as 103.35. "Syntax" column: new keywords needed (budget: at most 35 reserved, 25 today; the target here is zero).

### 2A. Clean-code lints

| Check | Detects | Cost | False positives | Default | Syntax |
|---|---|---|---|---|---|
| naming convention | type or variant not UpperCamel, function or value not snake_case | S | low (the token-based reference finder in pkg.rs already assumes this split) | warn | none |
| dead private item | non-exposed function or type with no reference in its package | S per package | low | warn | none |
| unused export | exposed item no dependent uses | W | medium for library packages (std exposes `*` by design) | CI report only | none |
| shadowing | an inner `let` hides an outer name | S | medium: `let x = f(x)` is an idiom in immutable code | allow (project enables) | none |
| magic number | literal other than 0, 1, 2, -1 outside a `const` | S | high | allow | none |
| boolean parameter flag | `Bool` parameter on an exposed function (the fix is a two-variant `enum`, Layer 2 vocabulary) | S | low on exposed items only | warn | none |
| same-type parameter run | three or more consecutive parameters of one type on an exposed function | S | low | warn | none |
| deep nesting, long function, many params, cognitive | lane 047 | S | per 047 calibration | warn | none |
| duplicated block | identical token windows (30 tokens or more) across files | S but memory heavy | medium | CI only | none |
| feature envy proxy | a function references more items of one foreign package than of its own | needs the resolver (lane for `import`) | high until names are resolved, not matched on tokens | allow until then | none |
| commented-out code | a comment run that parses as statements | S | medium | warn | none |
| TODO without reference | `TODO` not followed by `(B-123)` or an issue id | S | low | allow (project enables) | none |
| ignored error | exists: must-use `Result` (G4, `discard`) | E | none | deny (already) | none |
| exposed item without doc or example | exposed item with no doc comment and no `examples` block (103.33) | S | low in library packages, high in apps | warn in packages with `kind = "library"`, else allow | none |

### 2B. Modularity lints

| Check | Detects | Cost | False positives | Default | Syntax |
|---|---|---|---|---|---|
| dependency cycle | E1503 (exists) | G | none | deny | none |
| layer violation | E1504 (exists); the doctrine wants `layer` inferred from `role` and the dependency order so the number disappears | G | none | deny | none |
| undeclared dependency, non-exposed use | E1502, E1501 (exist; token-based today) | G | low, until a local shadows a foreign name (docs/spec/PACKAGES.md limit) | deny | none |
| stable dependencies, abstractness | a package depends on a less stable one | G | n/a | cut (no evidence, section 1.2) | none |
| fan-in, fan-out, god package | W1503, W1504, W1505, W1501 (exist) | G | medium (std has fan-in by design) | warn | none |
| shared mutable global state | a mutable global | S | none: `static NAME: T = literal` is immutable and `static mut` is already E0407 (parser); nothing to lint | n/a | none |
| exposed internals through types | an exposed signature mentions a non-exposed type of its own package (leak); E1505 covers foreign types | T | low | deny | none |
| transitive dependency leak | an exposed signature mentions a type from a package not in `depends` | T | low | deny (E1502 territory) | none |
| package cohesion | items that never reference each other, as a fraction | S | weak metric | report only in `--arch-report`, never a level | none |
| shared kernel discipline | `shared = [..]` names a package not declared `kernel = true` (the anti-corruption escape used on a non-kernel) | G | low | warn | none |

### 2C. Architecture patterns as declarative rules in the manifest

Five primitives carry everything below. Each is one manifest line, checked in the package pass, no syntax:

1. **`role`** (G): `domain`, `adapter`, `app`. Rule: a `domain` package depends only on `domain` packages and declared kernels (`std`), so an `adapter` is never a dependency of a `domain`; `adapter` packages depend on domains and kernels; `app` is unrestricted. Ports are traits the domain exposes (lane 035); adapters implement them. This is hexagonal in one word per package.
2. **`effects`** (E): the effect set the package's functions may have, exposed or not (`[]` = pure). `role = "domain"` implies `effects = []` unless overridden (`effects = ["Clock"]`). "No I/O in the domain" is this line.
3. **`pure`** (E): globs of function names that must infer to the empty effect set: `pure = ["apply*", "get_*", "find_*", "is_*"]`. Event-sourcing `apply` purity (PRD 6.11) and CQRS queries are this line; commands are everything else.
4. **`opaque`** (T): types that are nameable outside the package but constructible and field-readable only inside. Value objects with validating constructors are `opaque = ["Money", "Email"]` plus an exposed `money(cents: Int): Result[Invalid, Money]`. E1501 today hides the name entirely; `opaque` is the middle setting.
5. **`aggregates`** (T): types whose fields may not contain another aggregate type, transitively through plain structs; only its id type (`OrderId`, or `Id[Order]` from std) may appear. This gives "references by identity only" with no `aggregate` keyword (docs/spec/PACKAGES.md lists the keyword as not implemented; the manifest form needs no identity type in the calculus, only a naming rule `<Type>Id` or the std `Id[T]`). "One aggregate per transaction" needs a transaction concept the language does not have; not checkable; dropped.

Derived rules: repository-per-aggregate = an exposed trait `Repository[Order]` in a `domain` package with an implementor only in `adapter` packages (needs 035; a T plus G check); anti-corruption layer = E1505 as it stands plus the shared-kernel lint; event-sourcing = `pure = ["apply*"]` and `opaque` on the event types; CQRS = `pure` globs on query names.

Manifest, an order service with six packages:

```toml
# orders/caiman.toml
package = "orders"
role = "domain"                          # implies effects = [], no adapter deps
depends = ["std"]
exposes = ["place_order", "Order", "OrderId", "Money", "OrderRepo", "apply"]
opaque = ["Money", "OrderId"]
aggregates = ["Order"]
pure = ["apply*", "find_*"]

# orders-pg/caiman.toml
package = "orders-pg"
role = "adapter"
depends = ["std", "orders"]
exposes = ["PgOrderRepo"]

# app/caiman.toml
package = "app"
role = "app"
depends = ["std", "orders", "orders-pg", "billing", "billing-http"]
exposes = ["main"]
```

Lines written: about 7 for the domain, 4 per adapter, 4 for the app; a six-package project writes under 30 lines, and only the `role` line is new relative to lane 018. A project that writes no `role` gets exactly today's behaviour.

Project level, `caiman-lint.toml` (found upward from the entry, as today):

```toml
[levels]                     # allow | warn | deny
role = "deny"
effects = "deny"
pure = "deny"
opaque = "deny"
aggregates = "warn"
boolean_flag = "warn"
unused_export = "allow"
[limits]                     # lane 047 and the W15xx limits
max_fn_lines = 60
[baseline]
file = "lint-baseline.json"  # existing violations; may only shrink
```

### 2D. True pattern enforcement ("this package is a Strategy")

Honest assessment: enforcing GoF patterns is not a good idea, and it is not a language feature at all, for three reasons. (1) In Caiman, Strategy is a function value or a trait, Command is a function value in a `Registry`, Visitor is `match`, State is an `enum`, Observer is a channel, Singleton is a `unique` resource. A declaration "this is a Strategy" would verify that a trait exists, which the trait already does; it adds a name and no guarantee. (2) The patterns with a shape a checker could verify beyond the type system (Observer, Singleton) are the two with the worst empirical record (section 1.3). (3) Every declaration system that tried (LePUS3, PEC, DPML) died unadopted, and Java's experience with pattern-named interfaces (`IOrderFactoryStrategy`) is the outcome to avoid.

If it existed, a declaration would be a manifest line, never a keyword: `patterns = ["hexagonal", "event-sourced", "cqrs"]`, where each name expands to a bundle of the section 2C primitives, and `caiman-proto --arch-report` prints, per package, the patterns it claims, the rules each expands to, pass or fail, and the baseline count. A scaffold (`caiman new --pattern circuit-breaker`) copies a std template; that is tooling, not checking. What makes it valuable: the names are few (under ten), each expands to rules that already exist, the report is readable by a reviewer, and nothing is mandatory. What makes it harmful: any pattern that is a code shape rather than a dependency or effect fact (the checker would verify names, and people would rename to pass); mandatory claims; pattern words that leak into syntax; one-implementation interfaces demanded "for testability" when the simulator seam (103.31) already provides the test double without an interface.

### 2E. Catalogue of 64 patterns: native expression, checkability, verdict

Columns: native expression in Caiman (feature, or the std module that should provide it); check (what a conformance rule could verify, and its cost class); verdict on enforcement: **V** valuable, **N** neutral (a std module or template is the right form, a check adds nothing), **H** harmful (a check would force ceremony or verify only names). Lane 035 = traits, `dyn`, `Registry`; P6b = closures.

| ID | Pattern | Family | Native expression in Caiman | Checkable rule, cost | Verdict |
|---|---|---|---|---|---|
| P01 | Abstract Factory | GoF creational | a trait with constructor methods (035); usually a `Registry[K, fn(): T]` | trait exists: T, trivial | H: verifies a name |
| P02 | Builder | GoF creational | a struct of options plus `fn build(o: Opts): Result[E, T]`; `opaque` keeps invariants | `opaque` plus one exposed constructor returning `Result`, T | N: a template |
| P03 | Factory Method | GoF creational | a function returning the type; `opaque` makes it the only way in | same as P02 | N |
| P04 | Prototype | GoF creational | values are immutable and shared by count; `clone` on `unique` only | none needed (ownership makes copying explicit) | N |
| P05 | Singleton | GoF creational | a `unique` resource created once in `main` and passed down; no globals exist | "one construction site of type T in the program", W | H: globals are the bug the language already removes |
| P06 | Adapter | GoF structural | `impl Trait for Foreign` in an `adapter` package (035) | `role = "adapter"` holds the impl, domain holds the trait: G plus T | V (as the hexagonal rule, not as "Adapter") |
| P07 | Bridge | GoF structural | a trait parameter or a `dyn` field | none | H |
| P08 | Composite | GoF structural | recursive `enum` plus `match` | exhaustiveness (exists) | N |
| P09 | Decorator | GoF structural | a wrapper struct implementing the same trait; closures after P6b | none useful | H |
| P10 | Facade | GoF structural | a package's `exposes` list IS the facade | `max_exposed` (W1501 exists) | V (exists) |
| P11 | Flyweight | GoF structural | counted shared values and arenas; interning in std `data` | none | N |
| P12 | Proxy | GoF structural | a wrapper with the same trait; remote proxies are `Net`-effect adapters | effect on the proxy only: E | N |
| P13 | Chain of Responsibility | GoF behavioural | a `List[fn(Req): Option[Resp]]` or a fold; std `pipeline` | none | H |
| P14 | Command | GoF behavioural | a function value in a `Registry` (76.2); undo = an `enum` of commands with `match` | `Registry` type exists | N |
| P15 | Interpreter | GoF behavioural | `enum` AST plus `match` (the identity feature) | exhaustiveness | N |
| P16 | Iterator | GoF behavioural | `for x in`, iterator chains after P6b | none | N |
| P17 | Mediator | GoF behavioural | a channel and one owner riverflow | none | H |
| P18 | Memento | GoF behavioural | immutable values: the old value IS the memento | none | N |
| P19 | Observer | GoF behavioural | a channel per subscriber, or a `Registry` of handlers | "every subscriber is removed on close" is a resource rule (exists for resources) | H beyond resources; worst evidence (Vokáč) |
| P20 | State | GoF behavioural | `enum State` plus `match (state, event)` | see P64 | V as P64 |
| P21 | Strategy | GoF behavioural | a function value, a trait bound, or `dyn` | none | H |
| P22 | Template Method | GoF behavioural | a function taking function values; traits with defaults are out (103.28: no blanket impls) | none | H |
| P23 | Visitor | GoF behavioural | `match` over a sealed trait or `enum` | exhaustiveness (exists, E-level) | V (exists as `match`) |
| P24 | Reactor | concurrency (POSA2) | the runtime's event loop (`rt_os` epoll, 103.11); user code never writes one | platform calls only inside `runtime/os/` (gate exists) | V (exists) |
| P25 | Proactor | concurrency | io_uring path, opt-in (runtime) | same | N |
| P26 | Active Object | concurrency | a riverflow owning state plus a request channel (the broker's `owner`) | state not `Send` cannot leak: G2 (exists) | V (exists as `Send`) |
| P27 | Monitor | concurrency | shard-owned state; locks in std `sync` for the rare case | none beyond G2 | N |
| P28 | Pipes and Filters | concurrency | riverflows joined by channels; std `stream` | stage functions pure except channel effects: `pure` globs, E | V (via `pure`) |
| P29 | Worker Pool | concurrency | `spawn` N riverflows over one channel; std `sync.pool` | `Spawn` only under a `scope` (G3 exists) | N |
| P30 | Producer-Consumer | concurrency | `channel(n)` with a policy (Block default) | channel policy declared: exists | N |
| P31 | Actor | concurrency | std layer 2 `actor` over riverflow plus channel (STDLIB_LAYERS) | `Send` on messages (exists) | N |
| P32 | Supervisor tree | concurrency | std `supervisor`, built on `scope` | spawn under scope (G3) | N |
| P33 | Future / Promise | concurrency | a riverflow handle's `join` | must-use handle (G4 territory) | N |
| P34 | Read-Write Lock | concurrency | mostly unnecessary (shard-owned state, immutable shared values); std `sync` | none | N |
| P35 | Double-Checked Locking | concurrency | does not exist: no shared mutable globals, no lazy statics | the language forbids the shape | N (already impossible) |
| P36 | Repository | enterprise / DDD | a trait in a `domain` package (`OrderRepo`), implementors in `adapter` packages; the domain calls it through `dyn` or a bound | trait in domain, impls only in adapters, impl methods carry `Disk`/`Net`, trait methods declare them: G, T, E | V |
| P37 | Unit of Work | enterprise | a `unique` transaction value closed by a resource rule (`closes`) | resource must be consumed (exists) | N |
| P38 | CQRS | enterprise | `pure` globs for queries; commands return `Result` and carry effects | E | V (via `pure`) |
| P39 | Saga | enterprise | PRD: `durable` functions with compensations; v1: a state machine (P64) plus an outbox | compensation declared for every step: not checkable without `durable` | N (std template) |
| P40 | Outbox | enterprise | std `outbox` module over Disk plus Net | none | N (std) |
| P41 | Event Sourcing | DDD | `apply(state, event): State` pure; events `opaque`, versioned via upcasters (PRD) | `pure = ["apply*"]`: E; event types opaque: T | V |
| P42 | Aggregate | DDD | a struct listed in `aggregates`; children plain structs; other aggregates by id | identity-only references: T | V |
| P43 | Value Object | DDD | `opaque` type plus validating constructor returning `Result`; immutable by default already | T | V |
| P44 | DTO | enterprise | plain struct in a wire package; E1505 forces one at every boundary already | E1505 (exists) | V (exists); mandatory DTOs everywhere would be H |
| P45 | Specification | enterprise | a predicate function value; composition after P6b | none | H |
| P46 | Service Layer | enterprise | the `app` role | `role = "app"`: G | N |
| P47 | Anti-Corruption Layer | DDD | translation functions at the boundary; E1505 forbids foreign types in exposed signatures; `shared` only for kernels | E1505 plus shared-kernel lint: T, G | V (exists) |
| P48 | Gateway | enterprise | an `adapter` package exposing one trait impl; `Net` effect lives there only | effects per role: E | V (via `role`) |
| P49 | Circuit Breaker | resilience | std `resilience.breaker` combinator (STDLIB_LAYERS layer 2) | none | N (std) |
| P50 | Retry with backoff | resilience | std `retry` with budget; bound requires `Idempotent` (ARCHITECTURE rule) | type rule exists (G5) | V (exists as a type rule) |
| P51 | Bulkhead | resilience | per-shard isolation plus std `bulkhead` | none | N |
| P52 | Backpressure | resilience | channel policies (Block, Drop, ...) and budgets | policy declared: exists | N |
| P53 | Idempotency Key | resilience | `Idempotent` marker trait plus a std key store | marker required by retry: exists | V (exists) |
| P54 | Sidecar | cloud | deployment shape, not code | none | N |
| P55 | Strangler | cloud | a `legacy` package behind an ACL (P47) and a routing registry | E1505, `shared` lint | N (P47 covers it) |
| P56 | Rate Limiter | resilience | std `resilience.ratelimit`; `Clock` effect | none | N |
| P57 | Timeout | resilience | `scope.timeout`, deadlines in `context` | an exposed `Net` function without a deadline parameter: S, high false positives | N |
| P58 | ADT / sum type | functional | `enum` with payloads (identity feature) | exhaustiveness | V (exists) |
| P59 | Result / Option | functional | `Result[E, T]`, `?`, must-use | exists (G4) | V (exists) |
| P60 | Fold / catamorphism | functional | `match` plus recursion; `fold` in std after P6b | none | N |
| P61 | Lenses | functional | not needed: immutable update syntax or `with`-style copy in std | none | N (do not add) |
| P62 | Free monad / tagless final | functional | the effect system IS the interpretation seam (handlers, simulator) | effects declared (exists) | N (never as a library pattern) |
| P63 | Type classes | functional | traits with bounds (035), no blanket impls | coherence (035) | V (exists) |
| P64 | State machine | functional | `enum State`, `enum Event`, `fn step(s, e): State` with exhaustive `match`; std `fsm` template | exhaustive transitions (exists); unreachable state: a per-function reachability over the match arms, S | V (exhaustiveness exists; the reachability lint is cheap) |

Count: 64 patterns; 24 marked V, of which 14 are already enforced by an existing rule (match exhaustiveness, `Send`, `Result`, E1505, `Idempotent`, the platform gate). The new V items reduce to the five primitives of 2C plus the P64 reachability lint. Marked H: 11, all GoF behavioural or structural idioms whose "conformance" would be a name check.

**Which get compiler conformance checks (12).** Hexagonal roles (P06, P48, P46 via `role`); no I/O in domain (`effects`); repository as port (P36; needs 035); CQRS and pipeline purity (P38, P28 via `pure`); event-sourcing apply purity (P41 via `pure`); value objects (P43 via `opaque`); aggregates by identity (P42 via `aggregates`); anti-corruption layer and shared kernel (P47, P44, P55); state-machine reachability (P64, P20); and the four that exist already and only need names in the report: exhaustive dispatch (P23, P58), retry needs `Idempotent` (P50, P53), `Send` isolation (P26), spawn under scope (P29, P32).

**Which become std modules or templates, never checks (15).** Builder and factory templates (P02, P03), actor and supervisor (P31, P32), worker pool and pipeline (P29, P28), outbox and saga (P40, P39), unit of work (P37), circuit breaker, retry, bulkhead, rate limiter, timeout (P49 to P51, P56, P57), the fsm template (P64). Scaffolded by `caiman new --pattern <name>` from a std template, with an `examples` block each.

**The fair hearing of the owner's idea.** The crazy version, "the language forces design patterns", fails on evidence (1.3) and on the budget (section 5). The fair version is "pattern conformance as an opt-in architectural contract, like ArchUnit for patterns": a package *claims* a pattern name in its manifest; the compiler expands the claim to rules it can actually verify (dependency direction, effect sets, type opacity, identity references, purity), reports per package what is claimed and what is violated, and the baseline ratchet makes adoption gradual. This version is worth building because it costs nothing new (the rules exist or are one lane away), the report is something a reviewer or an agent can read in a line per package, and the broker gives a first dogfood (`claims = ["hexagonal"]`: domain = log and index logic, adapters = socket and file I/O). Where mandatory enforcement would hurt, plainly: (a) Layers 0 to 3 and every script with no manifest would see architecture words; (b) a pattern that does not fit the program forces the Java outcome (interfaces with one implementation, DTOs at every call, factories for structs); (c) today's token-based reference finder produces false positives, and a deny-level rule on a false positive is a blocked build; (d) names in rules invite renaming to pass (`get_` on a function that writes); (e) 40 pattern words are more than the whole keyword budget, so none of them may become syntax; (f) no study shows the benefit, so a mandatory rule would be the one rule in the language with no evidence behind it. Opt-in, reported, ratcheted: yes. Mandatory: no.

## 3. Cost model

Measured today: the prototype front end (lex, parse, effect and type check) on the synthetic 100k-line program is 379 ms (docs/measurements/MEASUREMENTS.md M1, release, median of 7; the brief's 0.6 s is the ceiling), 280 ms in the incremental path; the broker (969 lines) compiles to C in 46 ms wall and `--emit-contexts` runs in 19 ms, package pass included. A 10 percent budget is therefore 40 to 60 ms at 100k lines.

| Class | Checks | Cost at 100k lines, estimate | Where it runs |
|---|---|---|---|
| G (package graph) | cycles, layers, roles, fan-in/out, god package, shared-kernel, transitive leak | microseconds: a project has tens of packages, the graph is already built by pkg.rs | every compile |
| E (effects) | `effects`, `pure`, repository effect split | free: the checker infers every function's effect set already; the rule is a set comparison per function | every compile |
| T (type structure) | `opaque`, `aggregates`, internal leak, E1505 | one walk over the types of exposed items; proportional to exposed signatures, not to lines | every compile |
| S (syntactic, per function) | naming, boolean flags, parameter runs, dead private items, commented-out code, TODO, 047 metrics, P64 reachability | one AST pass; at most a few percent of a 379 ms front end (unverified until 047 measures; Clippy's equivalents are a small fraction of a check) | every compile; cached per file by hash (the split build already hashes chunks: 52 ms at 100k) |
| W (whole-program) | unused export, feature envy with a resolver, duplicate blocks | needs all dependents or a token index of the whole program; duplicates are memory heavy | CI (`--lint-report --all`) and the graph: `tools/graph.py` already carries `depends` edges with `used` counts from `--emit-contexts --json`, so `unused export` is a graph query (`q blast` reversed), not a compiler pass |

Incremental cache: per-package results keyed by the package's file hashes; G rules re-run on every build (cheap); S results stored next to the lint baseline. Nothing here needs MIR. Measurement rule: lane 047 and the rules lane each report front-end time with rules on and off on the 100k program, bar set before: under 10 percent total for every-compile classes.

## 4. Recommended v1

### 4.1 Fifteen checks, with defaults

| # | Check | Class | Default | Exists |
|---|---|---|---|---|
| 1 | dependency cycle E1503 | G | deny | yes |
| 2 | undeclared dependency and non-exposed use E1501, E1502 | G | deny | yes |
| 3 | foreign type in exposed signature E1505, with `shared` only for `kernel = true` packages | T, G | deny; shared-kernel lint warn | partly |
| 4 | internal type leak (exposed signature names a non-exposed own type) | T | deny | no |
| 5 | `role` direction (domain never depends on adapter or app) | G | deny | no |
| 6 | `effects` per package (`role = "domain"` implies `[]`) | E | deny | no |
| 7 | `pure` globs | E | deny | no |
| 8 | `opaque` types | T | deny | no |
| 9 | `aggregates` identity-only references | T | warn | no |
| 10 | size and complexity (lane 047: lines, nesting, params, cognitive, file) | S | warn | lane 047 |
| 11 | fan-in, fan-out, exposed count, package items W1501 to W1505 | G | warn | yes |
| 12 | dead private item | S | warn | no |
| 13 | boolean flag and same-type parameter run on exposed functions | S | warn | no |
| 14 | exposed item without doc or example, in `kind = "library"` packages | S | warn | no |
| 15 | state-machine unreachable state (P64) and the `patterns` report (`--arch-report`) | S, G | warn; report | no |

Deny by default only where the check has no false positives given resolved names (1 to 8). The layer number (E1504) is kept for compatibility and derived from `role` when `layer` is absent, as the doctrine asks.

### 4.2 Manifest design

Package manifest keys, all optional, zero keywords: `role`, `effects`, `pure`, `opaque`, `aggregates`, `kernel`, `kind`, `patterns`, plus the existing `package`, `layer`, `depends`, `exposes`, `shared`. Project `caiman-lint.toml`: `[levels]`, `[limits]`, `[baseline]`. Exceptions: 047 proposes `allow(too_long, reason = "...")` on the item, but the prototype has no attribute syntax; use the comment-directive precedent of CORE_MAP_SPEC (`// core: id=...`): `// allow: too_long reason="parser table"` on the line before the item, reason mandatory, listed in the report. No new grammar.

Codes: E16xx for rules 4 to 8 at deny (six codes; the v1 cap is 120 codes, 106 exist, so this needs a budget line in DECISIONS), W16xx for modularity warnings, W17xx for clean-code warnings. Warnings have no cap in the doctrine today; propose one (40) and put the count in the complexity ratchet.

### 4.3 Migration: the baseline ratchet

Lane 047 builds the mechanism; the rules lane reuses it unchanged: `caiman-proto --lint-baseline write` records every current violation per rule, keyed by package and item (not by line, so edits elsewhere do not churn it, as docs/design/GRAPH_DESIGN.md argues for site ids); a violation in the baseline passes; a new one fails at its level; a fixed one is removed, and the file may only shrink (the gate fails if it grows). Adoption path for an existing project: add `role` lines, run the report, write the baseline, deny from day one, fix at leisure. Dogfood: std (`kernel = true`, `kind = "library"`) and broker (`claims = ["hexagonal"]`, which today would fail: `owner` and the socket code live in one package; splitting it is the first real test of the rules and of 103.4's closed-world claims).

### 4.4 Layers of the simplicity doctrine

Layers 0 to 3: no manifest, so no package, so no rule and no lint line; the layer gate (`tools/layer_check.sh`) counts stderr on the guide corpus and this design adds zero lines there. Layer 4 (packages): E15xx and the `role` rules, in plain words ("`orders` is a domain package and may not depend on `orders-pg`, an adapter"). Library authors: `kind = "library"`, doc lint, `opaque`. Architects: `patterns`, `--arch-report`, CI-only checks. The child sentence for the whole feature: "a package says what it shows and whom it uses; the compiler checks nobody cheats."

### 4.5 Cut

Instability and abstractness, package cohesion as a level, LCOM, magic numbers at warn, shadowing at warn, feature envy until the resolver exists, Singleton and Observer checks, any `pattern` or `aggregate` keyword, timeouts-as-a-lint, mandatory claims, "one aggregate per transaction".

## 5. Conflicts with the simplicity doctrine, and the Java-enterprise trap

1. **Zero stderr on success** (doctrine section 6) versus **default warn** (103.35). Resolution: lints exist only for packages with a manifest; the default package `main` is unchecked, as today. Record as a clarification to 103.35, not a reversal.
2. **Error code budget** (120): six new E codes fit; the W codes need their own line. Record the budget line before the lane starts.
3. **`layer` inferred and `shared` deferred** (doctrine audit): `role` supersedes the number; `shared` stays only as the kernel escape, which the shared-kernel lint polices.
4. **One spelling per idea**: `pub` and `exposes` are two visibility systems (docs/spec/PACKAGES.md open item 4); `opaque` makes three. The `import` lane must reconcile them into one (`exposes` wins; `pub` becomes effect-signature-only or disappears).
5. **The trap**: Java-enterprise code comes from rules that demand shapes (an interface per class, a DTO per call, a factory per constructor). Every rule here forbids a dependency, an effect or a construction; none demands an interface, a class or a layer that the program did not already want. The test seam stays the simulator (103.31), so "an interface for testability" is never required. If a future lane proposes a rule of the form "every X must have a Y", that is the ceremony signal; it needs the feature admission test and a corpus count showing the worse idiom it removes.

## 6. Lane plan and six experiments

Lane numbers are provisional; the architect assigns them.

| Lane | Content | Size | Depends on |
|---|---|---|---|
| 047 (queued) | size and complexity guards, levels, baseline ratchet, exception directive | 1 | 018 (done) |
| A: architecture rules v1 | `role`, `effects`, `pure`, `opaque`, `aggregates`, `kernel`, `kind`; E16xx, W16xx; internal-leak and shared-kernel checks; `--arch-report`; broker split into domain plus adapters as dogfood; compile-time measurement | 1 | 047 (levels, baseline); the effect checker as it is; not 035 |
| B: `import` and name resolution | doctrine action 9; replaces token matching; two packages may share a name | 1.5 | 018; before 035 lands its trait names |
| C: clean-code lints | dead private item, boolean flag, parameter run, doc lint, commented-out code, TODO, naming; W17xx | 0.5 | A (levels), B for dead-code precision |
| D: pattern claims and templates | `patterns = [..]` bundles, repository-as-port rule, P64 reachability, `caiman new --pattern`, std templates with `examples` | 0.5 | A, 035 (traits), 039 (examples) |
| E: CI-only and graph | unused export and duplicate blocks as `tools/graph.py q arch` and `--lint-report --all`; nightly gate row | 0.5 | A, 023 (done) |
| F: experiments 1, 2 and 6 | below, with the 028/036 blind-author harness | 1 | A, C |

Six experiments that could falsify the value (bars set here, before any result):

1. **Rules against real architectures.** Map three open-source repositories (one Go with `internal/` and a hexagonal layout, one Rust workspace, one Elixir project using `boundary`) to Caiman manifests by script (`go list`, `cargo metadata`, the boundary config), run the G and T rules, hand-review 50 hits. Falsified if more than 20 percent are false positives or if the rules find nothing the project's own tool did not.
2. **Blind authors under rules.** The 028 harness: three Haiku authors extend the pkg_demo app against a 6-line `role` manifest at deny; three without. Measure time to green, rule hits, and whether the message alone led to the fix. Falsified if the rules cost more than 15 percent extra time or fewer than 4 of 5 hits are fixed from the message.
3. **Goodhart test on 047.** Take std and broker, run the size guards, then let a Haiku agent "fix" the violations; measure the mutation kill rate (103.31) and the fan-out before and after. Falsified if the kill rate drops or fan-out rises: the lint caused splitting without benefit.
4. **Compile-time cost.** The 100k synthetic program split into 50 packages with roles and `pure` globs; front end with rules on and off, median of 7. Falsified if every-compile classes exceed 10 percent.
5. **Broker dogfood.** Declare `claims = ["hexagonal"]` and `pure = ["apply*"]` on the broker, split it as the rules demand, and check two measurables: the domain package runs under the simulator with no disk adapter linked, and the K and D differential gates stay 100 of 100 with CPU per request within noise. Falsified if the split costs CPU or does not isolate the domain.
6. **Defect test.** Two Haiku agents each add the same feature to the split broker (a new API key with a stateful handler), one with the rules at deny, one with them off; the differential corpus and the simulator count defects. Three rounds; falsified if the rule side does not have fewer defects in at least two of three, or if it changes more lines.

If experiments 1, 2 and 6 all fail, the rules stay at the level lane 018 shipped (cycles, visibility, layers) and the pattern claims are dropped; if 4 fails, the S class moves to CI.

## 7. Rule packs: the language, the facts, the measured cost and the first patterns (lane 173, B-532)

Date 2026-10-21, lane 173, on main 64a9df04 (prototype/ identical to 7ba50946: `git diff --stat 7ba50946 64a9df04 -- prototype` is empty). Decided by DECISIONS 116.173. Every file:line below was re-checked by grep on that base (commands in lanes/done/173-HANDOFF.md). Prior-art claims are those of section 1 (web pass of 2026-10-12, not re-checked here). Numbers marked *measured* were taken by this lane; everything else is reading or design.

### 7.1 Fact inventory

A rule may query only a fact row of this table (constraint R2). "Missing" is what a rule needs and no flag prints today; the lane named in the last column adds it.

| Id | Fact | Where it is computed (file:function, line) | Flag that dumps it today | Missing | Adds it |
|---|---|---|---|---|---|
| F1 | package graph: per package layer, items, exposed count, depends, files, declared | prototype/src/pkg.rs `analyze` (504) into `Analysis.pkgs` / `PkgInfo` (81, 91); manifest from `load` (238) | `--emit-contexts [--dot\|--json]` (main.rs `emit_contexts_cli` 291; `emit_text` 815, `emit_json` 844, `emit_dot` 892; schema `caiman-contexts/1`) | the `role`, `kernel`, `kind` columns (manifest keys do not exist yet) | 174 |
| F2 | used names per package pair | pkg.rs `analyze` (504) into `Analysis.used` (87) | `--emit-contexts --json` (`uses` list) | nothing for the v1 rules (names are token-matched, not resolved: section 2B) | (resolver: B-492 sub-lane B) |
| F3 | exposed items: the `exposes` and `shared` lists, exposed count | pkg.rs `Manifest.exposes`, `.shared` (32, 33); count in `PkgInfo.exposed` (94) | count only, in `--emit-contexts`; the lists are the manifest file itself | the per-item rows (name, kind, exposed or not) | 174 |
| F4 | exposed signatures (type names per exposed item) | pkg.rs `analyze`, `sigs` (513), read by the E1505 check (647) | none | a dump of the rows, and the field types of exposed structs (for `opaque` and `aggregates`) | 174 |
| F5 | effect rows: inferred rows of private functions; declared rows of public ones | inferred: prototype/src/checker.rs `check`, `Report.inferred` (157); declared: prototype/src/parser.rs `FnDef.effects` (302) | inferred rows only, as text notes under `CAIMAN_TRACE=on` (main.rs `front_end_mono` 77, notes built at 119 to 124, printed at 847) | a structured dump with both kinds of row in one table | 174 |
| F6 | trait impls | parser.rs `Program.trait_impls` (80); prototype/src/types.rs checker set `trait_impls` (393), read at 939; prototype/src/mono.rs `lower_dyn` (381, read at 388) | none | any dump | B-492 sub-lane D |
| F7 | sealed sets (sealed trait to implementors) | types.rs `sealed` (401); mono.rs `lower_dyn` (381 to 388) | none | any dump | B-492 sub-lane D |
| F8 | size and complexity metrics per function and file | prototype/src/lint_size.rs `measure` (302) into `FnMetrics` (205) and `FileMetrics` (226); run in every compile only for packages with a manifest (pkg.rs `size_lints` 804 via `measure_world` 784) | `--lint-report [--all] [--dist] [--list]` (summary, violations, distribution; prototype/src/lint_cli.rs `report_cli` 25), `--lint-baseline` | a per-function row dump; on a program with no manifest nothing is measured unless `--all` is given | 175 (cognitive rows), later |
| F9 | monomorphization instances per generic function | mono.rs `monomorphize` (591) into `MonoStats` (486) | `--emit-mono-stats` (main.rs `emit_mono_stats_cli` 129) | nothing | none |
| F10 | allocation sites | prototype/src/allocs.rs `analyze` (843), `Report::to_json` (1073) | `--emit-allocs [--json]` (main.rs `emit_allocs_cli` 461; docs/spec/ALLOC_REPORT_SPEC.md) | nothing | none |

Two corrections to the lane's input facts, both verified by reading: (1) every compile already runs the package pass. `read_source_mapped` (main.rs 255) calls `package_gate` at line 270 (defined at 277), which runs `pkg::load` and `pkg::analyze`, and `analyze` lexes and parses every file a second time (pkg.rs 516 and 522). So F1 to F4 are computed in every compile and then dropped, and `--time-front` contains that second lex and parse. The lexer's sampled share agrees: 8.41 percent of `--time-front` instructions, about four lexes of the program at about 76 M each (sampled with `perf record`, an inference). (2) `--lint-report --all` on a program with no manifest does measure. It prints a 9-line summary, not nothing; without `--all` the default package is skipped.

### 7.2 Measured cost of dumping every existing fact in one compile (C2)

*Measurement, laptop, under load* (load average 40 to 49 on 12 cores during the runs, so no wall time is used). Binary: release `caiman-proto` built from main 7ba50946 (DECISIONS 73.1: compiler commit 7ba50946, no broker, no gcc). Program: `python3 prototype/tools/gen.py --lines 100000`, sha256 `285dba7160abea44af56f79b8ecffacb25093a472e5b0fc25d6e445a5872952e`. Method: `perf stat -r 3 -x, -e instructions:u`, mean of 3. Output went to /dev/null.

The orchestrator of this lane did not allow a cargo build, so no patched binary dumps everything in one run. The number is therefore **composed**. Each fact's cost inside one compile is the difference between an existing run that dumps it and the same pipeline without the dump. Adding the costs up assumes they do not overlap; that assumption is unverified, and lane 174 confirms it with the patch described in the handoff.

| Run | instructions:u |
|---|---|
| `--time-front` (the front end alone: lex, parse, check, the package pass, one extra lex) | **3,637,162,887** |
| `--emit-mono-stats` (the full front end of a compile, registries and mono included; dumps F9, one line) | 3,588,693,668 |
| `--emit-allocs --json` (front end plus F10 as 5.6 MB of JSON) | 4,090,030,133 |
| `--emit-allocs` (text, 836 KB) | 3,902,845,923 |
| `--emit-contexts --json` on its own (a second `load` plus `analyze`) | 1,424,103,045 |
| `--lint-report --all --dist` on its own (F8 for every function) | 503,756,548 |
| the same on a 3-line program (fixed process cost) | 784,457 |
| quiet run / `CAIMAN_TRACE=on` run (F5 as 9,154 note lines) | 3,979,665,862 / 3,984,813,530 |

| Fact | Marginal cost in one compile | Share of `--time-front` |
|---|---|---|
| F1, F2, F3 (the `Analysis` the package pass already built, printed) | about 0 (`emit_json` below the sampling resolution; 227 bytes) | about 0 |
| F5 inferred rows | 5,147,668 | 0.14 percent |
| F9 | about 0 (computed by every compile, one line) | about 0 |
| F10 as JSON (as text: 314,152,255, 8.64 percent) | 501,336,465 | 13.78 percent |
| F8 for every function, the default package included | 502,972,091 | 13.83 percent |
| **all existing facts, composed** | **1,009,456,224** | **27.75 percent** |

**The bar** (fixed before the lane; B-532): facts plus rules stay under 10 percent of front-end instructions:u, which is 363,716,288 on this program. **The dump of all existing facts does not fit: 27.75 percent, so the STOP RULE applies.** The facts that fit are F1, F2, F3, F5 and F9, about 5.1 M (0.14 percent). That leaves 358,568,620 instructions:u for the missing facts F4, F6 and F7, for the declared rows of F5 and for rule evaluation. Each lane that adds one of these measures it against what is left. F8 and F10 are CI-only facts: no every-compile rule may query them.

The cheapest fixes, recorded; none is built here:
1. F10 leaves the every-compile set. Allocation sites stay a report (`--emit-allocs`, `caiman report allocs`), and no first pattern needs them. Cost: nothing.
2. F8 for packages with no manifest stays a CI report. Two fixes would make it cheaper, both unmeasured. One: measure from the tokens the package pass has already lexed (about 76 M of the 503 M is one lex). Two: read `CAIMAN_LINT` once per process instead of once per call. `lint_size::force_deny` (lint_size.rs 28) calls `std::env::var` on every call, and `getenv` is about 11 percent of the lint run in a sampled `perf record` (sampled, so an inference).
3. The largest saving the profile shows is outside the rule packs. The package pass lexes and parses the whole program a second time in every compile: `--emit-contexts` alone costs 1,424,103,045, which is 39.15 percent of `--time-front`; whether all of it is in `--time-front` is inferred from the lexer share and unverified. If the package pass reused the front end's parse, the front end would shrink by about that amount, and the 10 percent bar would shrink with it, because the bar stays relative. Lane 174 should share the parse before experiment 4 (section 6) measures rules on and off. Otherwise the denominator includes a duplicate parse.

### 7.3 The rule-pack language

A rule pack is a directory with a `caiman.toml` that says `kind = "rules"` (a key lane 174 adds) and one file, `rules.toml`. It is written in the same TOML subset as the manifest and read by the same parser, `pkg::parse_manifest` (pkg.rs 172), extended with array tables. A pack is data: a list of rules, and each rule is one query over one fact table. There are no includes, no user functions, no recursion and no arithmetic beyond the comparison operators.

```toml
# std/rules/cqrs/rules.toml
pack = "cqrs"
version = "1"
facts = "caiman-facts/1"            # the fact schema the pack was written against
params = ["queries"]                # filled from the claiming manifest

[[rule]]
id = "query-pure"
over = "fn"                         # one fact table: package | dep | item | fn | impl | sealed | instance
where = { pkg = "$claimant", name = { glob = "$queries" } }
require = { effects = "empty" }     # every matching row must satisfy this
level = "warn"                      # the ceiling the pack suggests; the project's [levels] decides
message = "query `{name}` of `{pkg}` has the effects {effects}; a CQRS query is pure"
```

A package claims the pattern in its manifest: `patterns = ["cqrs"]` and `[patterns.cqrs] queries = ["get_*", "find_*"]`. Both are manifest keys. The project enables packs and sets their levels in `caiman-lint.toml` (`[levels] "cqrs.query-pure" = "deny"`).

Fact tables of the schema `caiman-facts/1`, built from the rows of section 7.1:

| Table | Fields | From |
|---|---|---|
| `package` | name, role, kind, kernel, layer, items, exposed, declared, fan_in, fan_out | F1, F3 |
| `dep` | from, to, declared, used (names), and the joined `from.role`, `to.role`, `to.kernel` | F1, F2 |
| `item` | pkg, name, kind (fn, type, trait), exposed, opaque, sig_types | F3, F4 (missing) |
| `fn` | pkg, name, exposed, effects, effects_source (declared or inferred) | F5 (declared rows missing) |
| `impl` | trait, type, trait_pkg, impl_pkg, method_effects | F6 (missing) |
| `sealed` | trait, implementors | F7 (missing) |
| `instance` | generic, count | F9 |

CI-only tables (`--arch-report --all`, never an every-compile rule): `metric` (F8) and `alloc` (F10).

Operators (closed set of seven): `eq`, `in` (value in a list), `glob` (name glob, `*` only), `subset` (a set field is a subset of a list), `empty`, `max` (a number at most N), `not` (wraps one of the others). There are two rule forms. `require` holds for every row that `where` matches. `expect` needs at least one row that `where` and `expect` match: repository-as-port says "this trait has an implementor in an adapter package". The only join is a field that names a package (`from`, `to`, `pkg`, `impl_pkg`), followed by one dot to read that package's row. A pack cannot name a code. A violation at `warn` is W1532. At `deny`, the compiler reports it under the E-code it assigns to the rule's fact table, so the message names the pack and the rule (106.150 reuse): `dep` gives E1504, `fn` effects give E0301, `item` signatures give E1505. A rule over a table with no covering E-code (`package` counts, `impl`, `sealed`, `instance`) cannot be raised above warn.

Evaluation is one pass over the tables per rule: O(rules × rows). The one-level join is a map lookup. Limits are checked when the pack loads: at most 64 rules per pack, 256 list entries, 128 bytes per glob and 64 KiB per pack file.

### 7.4 Loading and trust model (constraint R1)

**Where packs come from.** A pattern name resolves first to `std/rules/<name>/`, then to a package of the project tree with `kind = "rules"`. There is no registry, no download and no network in v1. The loader opens exactly two files, `caiman.toml` and `rules.toml`, inside the pack's own directory, and refuses a path that leaves it (`..` or a symbolic link out). The report prints each pack's name, version and the sha256 of its `rules.toml`.

**What a malicious or broken pack can do.** (a) Emit false warnings. (b) Fail a build, but only for a rule the project itself raised to deny in `caiman-lint.toml`: a pack's own `level` is a ceiling at warn until the project says more. (c) Make the report say that a claim passes when its rules check too little. The report lists every rule each claim expands to, so a reviewer sees the gap. (d) Spend at most the bounded evaluation above. (e) See the facts of the program being compiled, which the developer already has.

**What it cannot do.** Run code. Read or write any file outside its directory. Open a socket. Change parsing, types, code generation or any existing diagnostic. Suppress a compiler error: packs only add diagnostics, and no pack can say allow. Choose or spoof an E-code. Loop, because the language has no recursion and no includes. Load another pack. A pack that fails to load (bad TOML, an unknown table or field, a limit exceeded, a schema mismatch) gives W1531 and its rules do not run; the report says so, so a broken pack is never a silent pass.

**Seam test (docs/design/EXTENSION_TEST.md method, paper spec).** A rule pack is a compiler-extension seam (103.36). It FITS once one seam exists: the `caiman-facts/1` tables are built in the compile that already holds the facts, not by a second load. With that seam, a pack is written, versioned and tested like any package, with no core change per pack. The seam is lane 174's fact dump, together with fix 3 of 7.2.

### 7.5 Report format, feeding the graph

`--arch-report [--json] [--all]` (lane 174; `caiman report arch` in docs/design/FRONT_END_DESIGN.md) prints one line per package in text form: role, claims, and for each claim the rules it expands to with pass, fail or baselined counts. The JSON schema is `caiman-arch/1`:

```json
{"schema": "caiman-arch/1", "compiler": "<commit>", "program": "<entry>",
 "packs": [{"name": "cqrs", "version": "1", "sha256": "..."}],
 "packages": [{"name": "orders", "role": "domain", "claims": ["cqrs"],
   "rules": [{"id": "cqrs.query-pure", "level": "deny", "pass": 11, "fail": 1, "baselined": 0}],
   "violations": [{"rule": "cqrs.query-pure", "code": "E0301", "item": "find_order", "file": "orders/find.cm", "line": 12}],
   "memory": {"handlers": [...]}}]}
```

The package names are those of `caiman-contexts/1`, so `tools/graph.py refresh` can write `bench/arch/<build>/<program>.arch.json` beside `bench/contexts/` (graph.py 21, 280). The graph then gains node attributes (role, claims, failed rules) and edge attributes (the `dep` rows that violate a rule) without a new identity scheme. Baseline keys are `(rule id, package, item)`, never a line number, as in 4.3.

### 7.6 The first patterns (13), limited by the STOP RULE

Each pattern is one pack in `std/rules/`. Under the STOP RULE the v1 list stops at the facts that fit, F1, F2, F3, F5 and F9; patterns 1 to 9 use only those (the declared rows of F5 come with lane 174's fact dump). Patterns 10 to 13 each need a missing fact. Each is admitted only when the lane that adds the fact measures it within the 358.6 M left (R2). No pattern needs F8 or F10.

| # | Pack (catalogue ids) | Rule, in words | Fact rows queried | Missing fact, lane |
|---|---|---|---|---|
| 1 | `acyclic` | no dependency cycle (names E1503 in the report) | F1 `dep` | none |
| 2 | `hexagonal` (P06, P46, P48) | a `domain` package depends only on `domain` and `kernel` packages; an `adapter` is never a dependency of a `domain` | F1 `package`, `dep` | `role`, `kernel` columns: 174 |
| 3 | `facade` (P10) | exposed count at most a parameter | F3 `package.exposed` | none |
| 4 | `no-io-domain` (section 2C `effects`) | every function of a `domain` package has effects that are a subset of the package's `effects` (default `[]`) | F5 `fn` | declared rows dumped: 174 |
| 5 | `cqrs` (P38) | functions matching the `queries` globs are pure | F5 `fn` | as 4 |
| 6 | `event-sourced` (P41, purity half) | `apply*` functions are pure | F5 `fn` | as 4; the opaque-events half is pattern 10 |
| 7 | `pipeline` (P28) | stage functions carry only channel effects | F5 `fn` | as 4 |
| 8 | `bounded-coupling` (W1503 to W1505 as one claim) | fan-in, fan-out and package size at most the parameters | F1, F2 | none |
| 9 | `anti-corruption` (P47, P44, P55) | E1505 holds, and `shared` names only `kernel` packages | F1, F3 (E1505 runs on F4 inside the package pass) | `kernel` column: 174 |
| 10 | `value-object` (P43) | an `opaque` type is built and field-read only in its package | F4 `item`, plus construction sites | F4 rows and construction sites: 174 |
| 11 | `aggregate` (P42) | an aggregate's fields hold other aggregates only by id | F4 field types | 174 |
| 12 | `repository` (P36) | a trait exposed by a domain package has implementors only in adapter packages, and their methods carry `Disk` or `Net` | F6 `impl`, F1, F5 | F6 dump: B-492 sub-lane D |
| 13 | `closed-dispatch` (P23, P58) | every `dyn` names a sealed trait; the report lists the implementors | F7 `sealed` | F7 dump: B-492 sub-lane D |

Left out of the first list: P64 reachability (it needs a new per-match fact, measured with sub-lane D), every size or complexity pattern (F8 is CI-only), and anything over allocation sites (F10 is CI-only).

### 7.7 Diagnostic routing for lanes 174 and 175 (C4)

These follow 106.150. A deny-level rule reuses an E-code whose meaning covers it, and the message names the case. An advisory rule takes a W-code. No E-code is added. The W numbers start at W1521, so they do not share a number with E1501 to E1507, whose meanings are different.

| Lane | Diagnostic | Default level | W-code (proposed) | At deny, reuses |
|---|---|---|---|---|
| 174 | role direction: a `domain` package depends on an `adapter` or `app` package | deny (in packages that write `role`) | W1521 | E1504 (dependency direction; the message names `role`) |
| 174 | a function exceeds its package's `effects` | deny | W1522 | E0301 (undeclared effect; the package declared the set) |
| 174 | a function matching a `pure` glob has effects | deny | W1523 | E0301 |
| 174 | an `opaque` type is constructed or field-read outside its package | deny | W1524 | E1501 (use of what the package does not expose) |
| 174 | internal type leak: an exposed signature names a non-exposed type of its own package | deny | W1525 | E1505 (type that may not cross the boundary) |
| 174 | an aggregate holds another aggregate by value | warn | W1526 | none (warn at most) |
| 174 | `shared` names a package without `kernel = true` | warn | W1527 | none (warn at most) |
| 174 | a `pure` glob matches no function | warn | W1528 | none |
| 174 | an `opaque` or `aggregates` entry names no type of the package | error | none | E1506 (the manifest names an item the package does not define) |
| 174 | a bad value for a new manifest key (`role = "x"`, a malformed glob) | error | none | the existing uncoded manifest error path (`pkg::parse_manifest`, "unknown or mistyped manifest key") |
| 174 | a baseline entry of a new rule can shrink | warn | none | W1608 (reused) |
| 174 | `// allow:` naming a new rule without a reason, or attaching to nothing | error, warn | none | E1606, W1609 (reused) |
| 174 | `--arch-report` | report, no diagnostic | none | none |
| 175 | cognitive complexity above `max_cognitive` (B-616: off by default, enforced under `strict`, 103.74) | allow | none | W1604 / E1604 (reused, existing pair) |
| 175 | `examples` block past the size threshold: suggest `<name>_test.cm` (B-508) | hint | none | H1607 (reused) |
| 175 | `caiman doc` on a file that fails the front end | error | none | the front end's own codes |
| sub-lane D (later, for the total) | a rule pack fails to load | warn | W1531 | none |
| sub-lane D | a pack rule is violated | warn | W1532 | per fact table: E1504, E0301, E1505 (7.3) |
| sub-lane D | `patterns` names an unknown pack | warn | W1533 | none |

Totals: the ratchet counts 14 W-codes today. Lane 174 adds 8 (W1521 to W1528), lane 175 adds 0, and sub-lane D would add 3, for 25 of 40. W1412 exists in types.rs but the ratchet does not count it (tools/complexity_ratchet.py reads only ERROR_CODES.md, lint_size.rs, lint_cli.rs and pkg.rs), so the true count would be 26. **Budget lines: keywords +0 (30), contextual words +0 (12), error codes +0 (106).** The new manifest keys (`role`, `effects`, `pure`, `opaque`, `aggregates`, `kernel`, `kind`, `patterns`, `unbudgeted`) are data, not language words, like `exposes` and `depends`, none of which is in tools/layers/contextual_words.txt.

**Scope of lane 174:** sub-lane A of B-492 only. It adds the manifest primitives `role`, `effects`, `pure`, `opaque`, `aggregates` and `kernel` (and `kind`, read but not checked), the `caiman-facts/1` dump of F1 to F5 inside the compile that holds them, `--arch-report` (`caiman-arch/1`), the diagnostics in the table above, and the 50-package generator below. It does not include `import` (sub-lane B), the clean-code lints (C), pattern claims and the pack loader (D), or the CI-only checks (E). **Scope of lane 175:** B-616, cognitive complexity off by default and enforced under `strict` with the existing W1604/E1604 pair, and B-508, `caiman doc`, which shows each function's `examples` under it, plus the existing H1607 hint. Neither lane starts before 116.173 is merged.

**50-package generator for experiment 4 (specified for lane 174, which builds it).** Add `--packages N` to `prototype/tools/gen.py`. It writes N directories, each with a `caiman.toml` (`role` cycling domain, adapter, app at a 3:2:1 ratio, `depends` on lower-numbered domain packages only, `exposes` the first tenth of the functions, `pure = ["get_*"]`), splits the same functions as `--lines` evenly across them, and writes an entry file that includes them all. The output must be deterministic, with its sha256 recorded, and must pass the front end with zero package diagnostics. Lane 174 measures rules on and off, and the shared-parse fix, on it.

### 7.8 The package memory statement (B-502)

A statement per spawned handler is computed from what the compiler already knows (constraint R4). It is printed by `--arch-report` (`memory` in `caiman-arch/1`) and is never a diagnostic in v1. For each function `h` that is the target of a `spawn` (parser.rs `ExprKind::Spawn { name }`, 405) in a package with a manifest:

`M(h) = A(h) + C(h) + F(h)`, plus a count of the heap sites outside arenas.

- **A(h), arena bytes (exists):** `arena a budget N` (parser.rs 426, R-REG-6). Over h's call tree, nested arenas add and sequential ones take the maximum: A(block) = max over its statements of (N(a) + A(body of a)) for an arena, or A(g) for a call of g. An arena without a budget, or a recursive call on the path, makes the statement unbounded and names the site. The note for an unbudgeted arena already exists (types.rs 529).
- **C(h), channel bytes (capacity exists, element size missing):** the sum of `capacity × element size` over `channel(n, ..)` calls in h's tree. The capacity is required (E1201, types.rs 5151); a capacity that is not a constant makes the statement unbounded. The element size is a C `sizeof` today, computed by gcc and not known to the compiler, so it is missing.
- **F(h), frame bytes (missing):** the frames on the deepest suspend chain from h. A riverflow's frames are heap state machines (runtime/rt_task.h, `rt_fhdr** frames`), and their sizes are C `sizeof`, so the compiler does not know them. They must be added, either as the MIR frame layout of COMPILER_ARCH A4 or as a size table emitted by cgen. Until then the statement prints "n frames, size not known".
- **Heap outside arenas:** counted values and Vec growth are not bounded by the statement. The report gives their number of sites, from F10 (a CI fact).

Formula for a package: the maximum of M(h) over its handlers, with each handler named. "RSS per connection" is M of the connection handler. **Opt-out:** the manifest key `unbudgeted = ["admin_*"]` (globs of spawn targets). The report lists those handlers as "opted out" and no longer as unbounded. No keyword and no contextual word is added; inside the code, the existing `arena a { }` with no budget stays the marker. Lane: the B-502 build lane (not scheduled) adds the statement to `--arch-report` after lane 174. A and C need only the AST and the capacities; F waits for the frame sizes.
