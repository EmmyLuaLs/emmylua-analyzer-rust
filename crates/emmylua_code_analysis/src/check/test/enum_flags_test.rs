//! Integer flag enums share the ordinary assignment, argument and flow checks.
use super::{Diagnostic, check_source};
use crate::DiagnosticCode::{
    self, AssignTypeMismatch, EnumValueMismatch, ParamTypeMismatch, UnnecessaryIf,
};
use crate::VirtualWorkspace;

const MODE: &str = "---@enum (flags) Mode\nlocal Bits = { Read = 1, Write = 4 }\n";

/// Check both the diagnostic and its exact source span, including duplicates.
#[track_caller]
fn check(source: &str, expected: &[(DiagnosticCode, &str)]) -> Vec<Diagnostic> {
    let mut diagnostics = check_source(source);
    diagnostics.retain(|d| {
        matches!(
            d.code,
            AssignTypeMismatch | ParamTypeMismatch | EnumValueMismatch | UnnecessaryIf
        )
    });
    diagnostics.sort_by_key(|d| d.range.start());
    let actual: Vec<_> = diagnostics
        .iter()
        .map(|d| (d.code, &source[d.range]))
        .collect();
    assert_eq!(actual, expected, "{source}\n{diagnostics:#?}");
    diagnostics
}

#[track_caller]
fn check_mode(body: &str, expected: &[(DiagnosticCode, &str)]) -> Vec<Diagnostic> {
    check(&format!("{MODE}{body}"), expected)
}

#[test]
fn accept_combinations_zero_and_report_unknown_bits() {
    check(
        r#"
            ---@enum (flags) Segment
            local Seg = { A = 1, C = 1 << 2 }
            ---@type Segment
            local mask = 5
            mask = 0
            mask = 2
            ---@param value Segment
            local function accept(value) end
            accept(Seg.A | Seg.C)
            accept(0x05)
            accept(8)
            accept(1 | 4)
            if ... then mask = 5 end
            if mask == 5 then accept(mask) end
            local cleared = mask & ~Seg.A
            local alsoCleared = Seg.C & ~1
            local masked = 0xff & Seg.C
            local bad = Seg.A | 8
            return mask, bad, cleared, alsoCleared, masked, Seg ~= nil
        "#,
        &[
            (AssignTypeMismatch, "2"),
            (ParamTypeMismatch, "8"),
            (EnumValueMismatch, "8"),
        ],
    );
}

#[test]
fn check_aliased_masks_in_expressions_and_comparisons() {
    check(
        r#"
            ---@enum (flags) Mask
            local Bits = { Read = 1, Write = 4 }
            ---@alias Mode Mask
            ---@type Mode
            local mode = 0
            local bad = mode | 2
            if mode == 8 then return bad end
            return mode | 5 | 0
        "#,
        &[(EnumValueMismatch, "2"), (EnumValueMismatch, "8")],
    );
}

#[test]
fn assignments_keep_the_previous_flag_value_until_the_write() {
    check_mode(
        r#"
            Bits.Read = Bits.Read | Bits.Write
            ---@type 5
            local result = Bits.Read
        "#,
        &[],
    );
    check_mode(
        r#"
            if ... then Bits.Read = Bits.Write end
            ---@type 4
            local result = Bits.Read
        "#,
        &[(AssignTypeMismatch, "Bits.Read")],
    );
}

#[test]
fn fold_integer_arithmetic_in_definitions() {
    check(
        r#"
            ---@enum (flags) Positive
            local Bits = { All = (1 << 63) - 1 }
            ---@type Positive
            local mask = 1
            mask = -1
        "#,
        &[(AssignTypeMismatch, "-1")],
    );
    check(
        r#"
            ---@enum (flags) Mode
            local Bits = { Read = 1, Write = 2 + 2, Both = -3 % 8, Copy = -(9 // -2) }
            ---@type Mode
            local mask = 0
            mask = 5
            mask = 2
        "#,
        &[(AssignTypeMismatch, "2")],
    );
}

#[test]
fn keep_the_mask_and_exact_value_after_integer_assignment() {
    check_mode(
        r#"
            ---@alias Access Mode
            ---@type Access
            local m = 1
            m = 4
            ---@type 4
            local current = m
            local bad = m | 8
            m = 0
            local bad_zero = 2 ~ m
            m = 5
            return current, bad, bad_zero, m | 16
        "#,
        &[
            (EnumValueMismatch, "8"),
            (EnumValueMismatch, "2"),
            (EnumValueMismatch, "16"),
        ],
    );
}

#[test]
fn keep_the_mask_after_a_conditional_assignment() {
    check_mode(
        r#"
            ---@param cond boolean
            local function update(cond)
                ---@type Mode
                local mask = 0
                mask = cond and 1 or 4
                mask = mask | 2
                return mask
            end
        "#,
        &[(EnumValueMismatch, "2")],
    );
}

#[test]
fn check_literal_kinds_in_equality_conditions() {
    check_mode(
        r#"
            ---@alias Also Mode
            ---@param m Also
            ---@param opt Mode?
            local function check(m, opt)
                if m == 2 then print(m) end
                if m == "Read" then print(m) end
                if false ~= m then print(m) end
                if m == 1.75 then print(m) end
                if -0.5 == m then print(m) end
                if "1" == m then print(m) end
                if m ~= nil then print(m) end
                if opt == nil then return end
                if m == 5.0 then print(m) end
                if 0 ~= m then print(m) end
                m = 4
                if m == true then print(m) end
                return m & ~1
            end
        "#,
        &[
            (EnumValueMismatch, "2"),
            (EnumValueMismatch, "\"Read\""),
            (EnumValueMismatch, "false"),
            (EnumValueMismatch, "1.75"),
            (EnumValueMismatch, "-0.5"),
            (EnumValueMismatch, "\"1\""),
            (EnumValueMismatch, "nil"),
            (EnumValueMismatch, "true"),
        ],
    );
}

#[test]
fn report_each_unsupported_operand_once() {
    check_mode(
        r#"
            local a = Bits.Read | 8 | Bits.Write
            local b = Bits.Read | (2 | Bits.Write)
            local c = 8 | Bits.Read | 16
            ---@param m Mode
            local function f(m)
                if (m == 8) then return end
                if m == 2 or m == 16 then return end
                return m & ~Bits.Read
            end
        "#,
        &[
            (EnumValueMismatch, "8"),
            (EnumValueMismatch, "2"),
            (EnumValueMismatch, "8"),
            (EnumValueMismatch, "16"),
            (EnumValueMismatch, "8"),
            (EnumValueMismatch, "2"),
            (EnumValueMismatch, "16"),
        ],
    );
}

#[test]
fn report_invalid_operands_in_long_chains() {
    check_mode(
        &format!("return Bits.Read{}", " | 8".repeat(256)),
        &[(EnumValueMismatch, "8"); 256],
    );
    for op in ["|", "~"] {
        let chain = format!(" {op} 4").repeat(256);
        check_mode(
            &format!("return Bits.Read{chain} {op} 8"),
            &[(EnumValueMismatch, "8")],
        );
    }
}

#[test]
fn check_only_bits_that_survive_a_filter() {
    check_mode(
        r#"
            ---@param m Mode
            local function f(m)
                ---@type Mode
                local a = (m | 0x2) & 5
                ---@type Mode
                local b = (~m) & 5
                ---@type Mode
                local c = (m | 2) & 7
                ---@type Mode
                local d = (~m) & 2
                local e = (Bits.Read | ~m) & 7
                local pair = m ~ 2 ~ 2
                local odd = m ~ 8 ~ 8 ~ 8
                local kept = (m | 0x02) ~ m
                return a, b, c, d, e, pair, odd, kept
            end
        "#,
        &[
            (EnumValueMismatch, "2"),
            (EnumValueMismatch, "(~m) & 2"),
            (EnumValueMismatch, "~m"),
            (EnumValueMismatch, "8"),
            (EnumValueMismatch, "0x02"),
        ],
    );
}

#[test]
fn clearing_one_bit_does_not_hide_a_later_invalid_operand() {
    check_mode(
        r#"
            ---@param m Mode
            local function f(m)
                local a = (m | 2) & 5 | 8
                local b = m ~ 2 ~ 2 | 0x08
                local c = (m | 2) ~ 10
                local d = ((m | 2) | m) ~ 2
                return a, b, c, d
            end
        "#,
        &[
            (EnumValueMismatch, "8"),
            (EnumValueMismatch, "0x08"),
            (EnumValueMismatch, "10"),
        ],
    );
}

#[test]
fn validate_optional_defaults_and_complements() {
    check_mode(
        r#"
            ---@param x Mode?
            ---@param m Mode
            local function f(x, m)
                ---@type Mode
                local none = x or 0
                ---@type Mode
                local valid = x or Bits.Read
                ---@type Mode
                local extra = x or 8
                ---@type Mode
                local text = x or "bad"
                ---@type Mode
                local inverted = ~m
                ---@return Mode, string
                local function read() return 1, "" end
                ---@type Mode
                local first = ~read()
                ---@type Mode
                local ored = (~m) | 0
                ---@type Mode
                local toggled = 0 ~ (~m)
                ---@type Mode
                local cleared = m & (~m | 0)
                local filtered = m & (~m | Bits.Read)
                local reverse = (~m | Bits.Write) & m
                local known = m & ((~Bits.Write) | Bits.Read)
                local clear = ~Bits.Write
                local masked = (clear | Bits.Read) & m
                ---@type Mode
                local restored = (~m) ~ (~5)
                return none, valid, extra, text, inverted, ored, toggled, cleared, restored
            end
        "#,
        &[
            (AssignTypeMismatch, "x or 8"),
            (AssignTypeMismatch, "x or \"bad\""),
            (EnumValueMismatch, "~m"),
            (EnumValueMismatch, "~read()"),
            (EnumValueMismatch, "(~m) | 0"),
            (EnumValueMismatch, "0 ~ (~m)"),
        ],
    );
}

#[test]
fn keep_the_enum_across_member_branch_joins() {
    check_mode(
        r#"
            if ... then Bits.Read = 1 else Bits.Read = 4 end
            return Bits.Read | 8
        "#,
        &[(EnumValueMismatch, "8")],
    );
}

#[test]
fn preserve_the_guarded_enum_and_report_the_value_that_failed() {
    let diagnostics = check_mode(
        r#"
            ---@enum (flags) Extra
            local Other = { Bad = 8 }
            ---@param m Mode
            local function check(m)
                if m == Bits.Read then print(m) end
                local bad = m | 8
                local mixed = m | Other.Bad
                ---@type Mode
                local invalid = Bits.Read | 8
            end
        "#,
        &[
            (EnumValueMismatch, "8"),
            (EnumValueMismatch, "Other.Bad"),
            (AssignTypeMismatch, "Bits.Read | 8"),
            (EnumValueMismatch, "8"),
        ],
    );
    assert!(
        diagnostics
            .iter()
            .any(|d| d.code == AssignTypeMismatch && d.message.contains('9'))
    );
}

#[test]
fn keep_the_guarded_mask_when_the_comparison_has_another_type() {
    check_mode(
        r#"
            ---@enum (flags) Low
            local L = { Read = 1 }
            local read = 1
            ---@param m Mode
            local function f(m)
                if m == L.Read then return m | 4 end
            end
            ---@param m Mode
            local function g(m)
                if m == read then return m | 8 end
            end
            return f, g
        "#,
        &[(EnumValueMismatch, "8")],
    );
}

#[test]
fn keep_integer_keys_and_check_final_mask_values() {
    check_mode(
        r#"
            local names = { [1] = "read", [5] = "both", Read = 2, Write = 3 }
            ---@type string
            local first = names[Bits.Read]
            ---@type string
            local both = names[Bits.Read | Bits.Write]
            ---@param single 1
            local function accept(single) end
            accept(Bits.Read)
            accept(Bits.Write)
            ---@type Mode
            local mask = Bits.Read | Bits.Write
            mask = mask & ~Bits.Read
            mask = ~Bits.Read
            mask = -Bits.Read
            mask = Bits.Read << 1
            mask = Bits.Read << 2
        "#,
        &[
            (ParamTypeMismatch, "Bits.Write"),
            (AssignTypeMismatch, "~Bits.Read"),
            (AssignTypeMismatch, "-Bits.Read"),
            (AssignTypeMismatch, "Bits.Read << 1"),
        ],
    );
}

#[test]
fn check_unions_and_narrow_targets_in_both_directions() {
    check_mode(
        r#"
            ---@param value Mode
            local function set(value) end
            ---@param single 1|4
            local function one(single) end
            ---@param good 0|5
            ---@param bad 1|8
            ---@param mode Mode
            local function check(good, bad, mode)
                set(good)
                set(bad)
                one(mode)
                one(Bits.Read)
                ---@type Mode
                local mask = good
                ---@type 0|1|4|5
                local all = mode
                ---@type Mode
                local both = 5
                one(both)
            end
        "#,
        &[
            (ParamTypeMismatch, "bad"),
            (ParamTypeMismatch, "mode"),
            (ParamTypeMismatch, "both"),
        ],
    );
}

#[test]
fn compare_submasks_and_literals_without_enumerating_bits() {
    check_mode(
        r#"
            ---@enum (flags) Small
            local Low = { Read = 1 }
            ---@enum (flags) Full
            local All = { Every = -1, High = 1 << 63 }
            ---@param m Mode
            ---@param all Full
            local function test(m, all)
                ---@type Small|4|5
                local complete = m
                ---@type Small|4
                local incomplete = m
                ---@type Mode|0|5
                local narrow = all
                ---@type Full
                local wide = m
                wide = -All.High
            end
        "#,
        &[(AssignTypeMismatch, "m"), (AssignTypeMismatch, "all")],
    );
}

#[test]
fn can_be_covered_by_an_ordinary_enum_and_literals() {
    let body = r#"
        ---@enum Single
        local Single = { Read = 1, Write = 4 }
        ---@param m Mode
        local function test(m)
            ---@type Single|0|5
            local x = m
            return x
        end
    "#;
    check_mode(body, &[]);
    let invalid = body.replace("Single|0|5", "Single|0");
    check_mode(&invalid, &[(AssignTypeMismatch, "m")]);
}

#[test]
fn narrow_as_integer_literals_in_comparisons() {
    check_mode(
        r#"
            ---@param value 1 | 4
            ---@param condition boolean
            local function check(value, condition)
                if value ~= Bits.Read then
                    ---@type 4
                    local remaining = value
                end
                local bit = condition and Bits.Read or Bits.Write
                if bit == 1 then return end
                ---@type 4
                local remaining = bit
            end
        "#,
        &[],
    );
}

#[test]
fn tags_select_the_corresponding_return_type() {
    check_mode(
        r#"
            ---@return_overload 1, string
            ---@return_overload 4, boolean
            local function get() return 1, "text" end
            local tag, value = get()
            if tag == Bits.Read then
                ---@type string
                local text = value
                return text
            end
        "#,
        &[],
    );
}

#[test]
fn a_flag_literal_cannot_absorb_an_integer_fallback() {
    check_mode(
        r#"
            ---@param condition boolean
            ---@param fallback integer
            local function check(condition, fallback)
                local selected = condition and Bits.Read or fallback
                if selected == Bits.Write then return true end
                return false
            end
            return check(false, 4)
        "#,
        &[],
    );
}

#[test]
fn flag_array_overloads_accept_optional_parameters() {
    check_mode(
        r#"
            ---@overload fun(xs: Mode[]?): string
            ---@param xs any
            ---@return boolean
            local function pick(xs) return false end
            ---@type string
            local numbers = pick({1, 4})
            ---@type string
            local names = pick({Bits.Read, Bits.Write})
            ---@type boolean
            local invalid = pick({1, 8})
            return numbers, names, invalid
        "#,
        &[],
    );
}

#[test]
fn complements_and_out_of_mask_operands_select_integer_overloads() {
    check_mode(
        r#"
            ---@overload fun(x: integer): string
            ---@param x Mode
            ---@return boolean
            local function pick(x) return false end
            ---@param m Mode
            local function check(m)
                ---@type string
                local a = pick(m | 8)
                ---@type string
                local b = pick(Bits.Read | ~m)
                ---@type boolean
                local c = pick(m & ~m)
                ---@type boolean
                local d = pick(m | 1)
                return m ~ ~m, a, b, c, d
            end
        "#,
        &[
            (EnumValueMismatch, "8"),
            (EnumValueMismatch, "~m"),
            (EnumValueMismatch, "~m"),
        ],
    );
}

#[test]
fn member_reads_use_the_current_value_for_numeric_keys() {
    let diagnostics = check_mode(
        r#"
            local t = {[1] = "old", [4] = 0}
            ---@type string
            local old = t[Bits.Read]
            Bits.Read = 4
            ---@type number
            local current = t[Bits.Read]
            ---@type 4
            local value = Bits.Read
            ---@type 1
            local stale = Bits.Read
            ---@enum (flags) Numeric
            local Indexed = { [1] = 1, Write = 4 }
            Indexed[1] = 4
            ---@type 4
            local written = Indexed[1]
            return written, Indexed[1] | 8
        "#,
        &[(AssignTypeMismatch, "Bits.Read"), (EnumValueMismatch, "8")],
    );
    assert!(
        diagnostics
            .iter()
            .any(|d| d.code == AssignTypeMismatch && d.message.contains('4'))
    );
}

#[test]
fn check_flag_elements_at_computed_indices() {
    check_mode(
        r#"
            ---@type Mode[]
            local modes = {}
            local i = 1
            modes[i] = 8
            modes[2] = 2
            modes[i + 1] = 0x08
            modes[i] = Bits.Read
            modes[i] = nil
            ---@type table<string, Mode>
            local opts = {}
            local key = "read"
            opts[key] = 16
            local member = "Read"
            Bits[member] = 32
        "#,
        &[
            (AssignTypeMismatch, "8"),
            (AssignTypeMismatch, "2"),
            (AssignTypeMismatch, "0x08"),
            (AssignTypeMismatch, "16"),
            (AssignTypeMismatch, "32"),
        ],
    );
}

#[test]
fn only_describe_the_annotated_table() {
    check(
        r#"
            local t = {}
            ---@enum (flags) Mode
            t.Bits, t.other = { Read = 1 }, { Read = 2 }
            ---@type 2
            local other = t.other.Read
            ---@enum (flags) More
            local Bits, extra = { Read = 1 }, { Read = 2 }
            ---@type 2
            local value = extra.Read
            Bits = {}
            ---@type 0
            local fallback = Bits.Read or 0
        "#,
        &[],
    );
}

#[test]
fn widen_loop_updates_and_keep_comparisons_boolean() {
    check_mode(
        r#"
            local mask = Bits.Read
            for i = 1, 2 do
                if mask == Bits.Write then
                    ---@type 4
                    local copy = mask
                    print(copy)
                end
                mask = mask ~ 1
            end
            if mask == 0 then return false end
            ---@param m Mode
            local function f(m)
                if (m == 8) == true then return end
            end
            return f
        "#,
        &[(EnumValueMismatch, "8")],
    );
}

#[test]
fn assigned_enum_tables_work_with_implicit_keys() {
    for (setup, name) in [("local Bits", "Bits"), ("local T = {}", "T.Bits")] {
        let source =
            format!("{setup}\n---@enum (flags) Mode\n{name} = {{1, 4}}\nreturn {name}[1] | 8");
        check(&source, &[(EnumValueMismatch, "8")]);
    }
}

#[test]
fn assigned_fields_retain_the_declared_flag_type() {
    check_mode(
        r#"
            ---@overload fun(x: integer): string
            ---@param x Mode
            ---@return boolean
            local function choose(x) return true end
            ---@type {mode: Mode}
            local opts = { mode = 1 }
            local before = opts.mode | 8
            opts.mode = 4
            local after = opts.mode | 8
            ---@type boolean
            local chosen = choose(opts.mode)
        "#,
        &[(EnumValueMismatch, "8"), (EnumValueMismatch, "8")],
    );
}

#[test]
fn require_exports_the_table_and_its_literal_members() {
    let mut ws = VirtualWorkspace::new_with_init_std_lib();
    ws.def_file("bits.lua", &format!("{MODE}return Bits"));
    for (ty, expression, valid) in [
        ("table", "bits", true),
        ("1", "bits.Read", true),
        ("Mode", "bits", false),
    ] {
        let source = format!("local bits = require('bits')\n---@type {ty}\nlocal x = {expression}");
        assert_eq!(
            ws.has_no_diagnostic(AssignTypeMismatch, &source),
            valid,
            "{source}"
        );
    }
}

#[test]
fn bitwise_operators_convert_only_integral_floats() {
    check_mode(
        r#"
            ---@type 5
            local a = Bits.Read | 4.0
            ---@type 5
            local b = Bits.Read | ~(-6.0)
            local invalid = Bits.Read | 4.0 | 8
            local complement = Bits.Read | ~0.0
            local computed = Bits.Read | (4 + 4.0)
        "#,
        &[
            (EnumValueMismatch, "8"),
            (EnumValueMismatch, "~0.0"),
            (EnumValueMismatch, "(4 + 4.0)"),
        ],
    );
}

#[test]
fn negating_a_mask_can_set_undeclared_bits() {
    check_mode(
        r#"
            ---@overload fun(x: integer): string
            ---@param x Mode
            ---@return boolean
            local function choose(x) return true end
            ---@param m Mode
            local function invert(m) return ~m end
            ---@type string
            local value = choose(invert(Bits.Read))
            return invert(Bits.Read) == -2
        "#,
        &[],
    );
}

#[test]
fn bitwise_operands_require_integers() {
    check_mode(
        r#"
            ---@param m Mode
            ---@param b boolean
            local function f(m, b)
                return m | "Read", m ~ 1.5, true & m, m | nil, m & 5.0, m | b, m | Bits
            end
        "#,
        &[
            (EnumValueMismatch, "\"Read\""),
            (EnumValueMismatch, "1.5"),
            (EnumValueMismatch, "true"),
            (EnumValueMismatch, "nil"),
            (EnumValueMismatch, "b"),
            (EnumValueMismatch, "Bits"),
        ],
    );
}

#[test]
fn preserve_the_inferred_mask_on_a_field_write() {
    check_mode(
        r#"
            local state = { mask = Bits.Read }
            state.mask = 4
            return state.mask | 8
        "#,
        &[(EnumValueMismatch, "8")],
    );
}

#[test]
fn flag_overloads_check_constructor_values_before_widening() {
    check_mode(
        r#"
        ---@overload fun(x: {mode: Mode}): string
        ---@param x any
        ---@return boolean
        local function use(x) return false end
        local key = "mode"
        ---@type string
        local good = use({[key] = 1})
        ---@type boolean
        local bad = use({[("mode")] = 8})

        ---@overload fun(xs: Mode[]): string
        ---@param xs any
        ---@return boolean
        local function pick(xs) return false end
        ---@return 1, 8
        local function pair() return 1, 8 end
        ---@type boolean
        local computed = pick({1, [1 + 1] = 8})
        ---@type boolean
        local multiple = pick({pair()})
        ---@type string
        local single = pick({(pair())})
        "#,
        &[],
    );
}

#[test]
fn check_constant_bitwise_expressions_only_in_flag_contexts() {
    check_mode(
        r#"
        ---@param value Mode
        local function set(value) end
        set(1 | 4)
        set((1 | 8) & 5)
        set(1 | 8)
        ---@type Mode
        local bad = 1 << 3
        ---@type Mode
        local inverted = ~1
        return 1 | 8
    "#,
        &[
            (EnumValueMismatch, "1 | 8"),
            (EnumValueMismatch, "1 << 3"),
            (EnumValueMismatch, "~1"),
        ],
    );
}
