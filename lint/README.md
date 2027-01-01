# Project lints

`lint/` holds the checks that are **this project's own rules** — the ones neither rustc nor clippy
states, because they are about how this tree is written rather than about a mistake the language
forbids. Standard-library Python, no build step: a file here runs in CI and in a pre-commit hook as
`python lint/<rule>.py check`.

| Rule | Script | `check` |
| --- | --- | --- |
| the shortest path | `lint/short_paths.py` | `python lint/short_paths.py check` |

## The short-path rule

The house style is stated in the root `Cargo.toml`: *a path is written with the shortest name that
still resolves* — `CppSyntaxKind`, not `cpp_parser::CppSyntaxKind`. `[workspace.lints.rust]`
`unused_qualifications = "warn"` enforces the half it can see: it fires when the short spelling is
**already in scope**, so an ambiguous name is never flagged and a variant keeps its `Enum::`.

The other half is this script's. It is the case that accumulates: the path's first segment was
**never imported**, so nothing shorter resolves and rustc says nothing — `crate::walk::discover_with(…)`
and `cpp_parser::CppTokenKind` are the two shapes it appeared in. The rule:

```text
crate::module::Item    ->  use crate::module;             module::Item
cpp_parser::Item       ->  use cpp_parser::Item;          Item
super::…::Item         ->  use super::…::Item;            Item
self::Item             ->  self:: is the current module: delete it
```

Every root is either a keyword (`crate`, `self`, `super`) or a workspace crate — discovered from
`crates/*/Cargo.toml` and `tools/*/Cargo.toml`, so a crate added tomorrow is covered today.

Left alone on purpose:

* a `use` declaration — that is where the name is imported;
* comments and strings, including rustdoc links such as ``[`crate::walk::f`]``;
* `$crate::…`, the metavariable that names the *defining* crate inside a `macro_rules!` body;
* a whole `macro_rules!` body: a bare `crate::` in one resolves where the macro is **expanded**, so
  rewriting it would change meaning rather than spelling;
* a path whose first segment is **already in this module's scope**. Then the short name either
  resolves to the same item (rustc's lint fires and owns it) or to a different one (the
  qualification is necessary — flagging it would be a false positive). Name resolution is what
  tells the two apart, and this script has none, so the segment being in scope means "not this
  case". Scopes are lexical: a `use` at the file root is **not** in scope inside `mod tests`, which
  is why the report reads the innermost module rather than the file.

## Running it

```bash
python lint/short_paths.py check                 # every *.rs in the tree, for CI
python lint/short_paths.py check crates/cpp_ls   # one directory, or files
python lint/short_paths.py check --since origin/main   # only what changed
python lint/short_paths.py fix crates/cpp_ls     # rewrite, then verify
python lint/test_short_paths.py                  # the rule's own tests
```

`fix` imports the first segment once per lexical module scope, strips `self::`, and rewrites only
executable code — never a `use`, a comment, a string, or a macro body. When two paths want the same
short name in one scope (`super::Compose` and `super::super::Compose`) it reports them and leaves
both: the fix is an alias, and that is a naming decision. It then runs
`cargo check --workspace --all-targets` and **restores every changed file** if that fails, so a
failed fix is a no-op rather than a half-edited tree. `--no-verify` skips the guard. Read the diff,
and run `cargo fmt` after it — the fixer does not reorder the imports it adds.

CI runs `check` in the `project-lints` job of `.github/workflows/test.yml`; the pre-commit hook runs
the same command on the staged Rust files, so a violation is caught before it is committed.

## The migration, and where it stands

The tree was migrated crate by crate with `fix`, each verified by `cargo check` and the workspace
suite: **3 274 occurrences in 277 files**, down to **0**. Three sites the sweep uncovered were not
mechanical — kind equalities spelled `CppSyntaxKind::from(x.kind()) == CppSyntaxKind::Y` that the
`cpp_parser::` prefix had kept out of `api_style`'s pattern; they now ask `CppY::can_cast(…)`, and
`ContractSpecifierSeq`, which no typed wrapper names, joined that test's `NO_TYPED_NODE` list.

A new violation fails the check. There is no baseline and no exemption list: the rule is cheap to
follow, one `use` per segment.

## Adding a rule

Each rule is one standard-library script with a `check` mode that prints `file:line: …` and exits
non-zero on a violation, a unit test beside it that imports the script by path, and a line in the
table above plus a hook in `.pre-commit-config.yaml`. Rules are about **how this tree is written** —
anything rustc or clippy already decides belongs to them, not here.
