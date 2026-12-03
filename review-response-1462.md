# Response to code review: include merged class members in module pages (#1462)

Thanks for the review. The follow-up is in commit
`663d7914 fix(doc_cli): scope module class merge to the module file`; the
original fix is `3762745f`.

## Addressed

### 1. O(n) linear scan per module

`DocModel` now builds a class index once during construction:

```rust
classes_by_full_name: HashMap<String, Vec<usize>>,
```

It is populated while `types_by_key` is built, and `members_for_module()`
looks the module name up through this map instead of scanning `self.types`.

### 2. Name collision by `full_name`

The lookup now requires the class to be declared in the module's own file:

```rust
fn class_for_module(&self, module: &DocModule) -> Option<&DocType> {
    let module_path = module.path.as_ref()?;
    self.classes_by_full_name
        .get(&module.name)?
        .iter()
        .map(|idx| &self.types[*idx])
        .find(|ty| ty.locations.iter().any(|loc| &loc.file == module_path))
}
```

If the module has no path, no class is merged. A same-named class from a
different file no longer leaks members into the module page.

### 3. Duplicate members / dedupe identity

Added `html_module_page_dedupes_class_members_when_export_type_is_class`.
When `---@class table` is attached to the exported table, both
`members_of_type(export_type)` and the class projection contain the same
members. The test checks that `table.tarantool_extra` and `table.copy` appear
exactly once, exercising the existing `dedupe_members` behavior.

### 4. Cloning the whole member list

Replaced:

```rust
members.extend(doc_type.members.clone());
```

with:

```rust
members.extend(doc_type.members.iter().cloned());
```

so no temporary `Vec` is allocated for the class members.

### 5. Shared lookup logic

The class lookup is now a single helper, `class_for_module()`, used by
`members_for_module()`. Further callers can reuse the same name/file rules.

### 6. Comment accuracy

The comment now states that the class must be declared in the module file and
that `DocType::members` contains the merged stdlib + workspace members.

### 7. Test coupled to `table.insert`

Removed the hardcoded stdlib-symbol assertion. The test now reads both
`class/table.html` and `module/table.html`, extracts `table.*` member ids
from the class page and asserts that every one of them is present on the
module page. This also covers the merged stdlib members without depending on
a specific symbol.

### 8. Negative test

Added `html_module_page_ignores_same_named_class_from_another_file`:

- `table.lua` exports a table with `table.copy`;
- `extra.lua` declares `---@class table` with `foreign_field`;
- the module page must contain `table.copy` but must not contain
  `foreign_field`.

### 9. `---@meta` + returned table

The fixture keeps the `---@meta` + `local m = {}` + `return m` shape used by
the existing module fixtures and Tarantool-style stdlib stubs. It exercises
the same hybrid module/class authoring pattern that triggered the issue.

## Verification

```
cargo test -p emmylua_doc_cli --test html_modules
-> 9 passed

cargo test -p emmylua_doc_cli
-> 71 passed
```
