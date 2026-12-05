use crate::{DiagnosticCode, Emmyrc};

use super::check_source_with_emmyrc;

fn assert_contract(source: &str) {
    let mut config = Emmyrc::default();
    config
        .diagnostics
        .enables
        .push(DiagnosticCode::NeedCheckNil);
    let diagnostics = check_source_with_emmyrc(source, config);
    let mut actual: Vec<_> = diagnostics
        .iter()
        .filter(|diagnostic| {
            matches!(
                diagnostic.code,
                DiagnosticCode::AssignTypeMismatch
                    | DiagnosticCode::ParamTypeMismatch
                    | DiagnosticCode::ReturnTypeMismatch
                    | DiagnosticCode::UndefinedField
                    | DiagnosticCode::MissingFields
                    | DiagnosticCode::NeedCheckNil
                    | DiagnosticCode::InjectField
            )
        })
        .map(|diagnostic| {
            let start = usize::from(diagnostic.range.start());
            source[..start]
                .bytes()
                .filter(|byte| *byte == b'\n')
                .count()
                + 1
        })
        .collect();
    actual.sort_unstable();
    let expected: Vec<_> = source
        .lines()
        .enumerate()
        .filter_map(|(line, text)| text.contains("-- Error:").then_some(line + 1))
        .collect();
    assert_eq!(actual, expected, "{source}\n{diagnostics:#?}");
}

#[test]
fn required_fields_at_use_before_and_after_write() {
    assert_contract(
        r#"
        ---@param value {text: string}
        local function consume(value) return value.text end

        local value = {sub = {}}
        value.sub.text = 'nested'
        local before = consume(value) -- Error: sub.text does not supply text.
        value.text = 'hello'

        local completed = {}
        completed.text = 'hello'
        local after = consume(completed)
        return before, after
        "#,
    );
}

#[test]
fn required_fields_at_use_follow_reaching_branches() {
    assert_contract(
        r#"
        ---@param flag boolean
        local function build(flag)
            local value = {}
            if flag then value.text = 'hello' end
            ---@type {text: string}
            local required = value -- Error: the other branch leaves text absent.
            ---@type {text?: string}
            local optional = value
            ---@type {text?: integer}
            local wrong = value -- Error: the optional field still has a string value.
            return required, optional, wrong
        end

        ---@param flag boolean
        local function guarded(flag)
            local value = {text = 'hello'}
            if flag then value.text = nil end
            if not value.text then return end
            ---@type {text: string}
            local result = value
            return result
        end

        ---@param flag boolean
        local function clear(flag)
            local value, _ = {text = 'hello'}
            if flag then value.text = nil end
            ---@type {text: string}
            local result = value -- Error: the write clears text on one branch.
            return result
        end
        "#,
    );
}

#[test]
fn required_fields_at_use_follow_local_conditions() {
    assert_contract(
        r#"
        ---@param value {text: string}
        local function consume(value) return value.text end

        local enabled = true
        local plain = {}
        if enabled then plain.text = 'ready' end
        consume(plain)

        ---@param flag boolean
        local function repeated(flag)
            local value = {}
            if flag then value.text = 'ready' end
            if flag then consume(value) end
            flag = false
            return flag
        end

        ---@param flag boolean
        local function changed(flag)
            local value = {}
            if flag then value.text = 'ready' end
            flag = not flag
            if flag then consume(value) end -- Error: this can select the path with no write.
        end
        "#,
    );
}

#[test]
fn required_fields_at_use_ignore_escapes_on_exiting_branches() {
    assert_contract(
        r#"
        ---@param value {text: string}
        local function consume(value) return value.text end

        ---@param flag boolean
        local function build(flag)
            local value = {}
            if flag then
                value.text = 'ready'
                local _saved = value
                return
            end
            consume(value) -- Error: the branch that wrote text does not reach here.
        end

        ---@param flag boolean
        ---@param expose fun(value: table)
        local function escaped(flag, expose)
            local value = {}
            if flag then expose(value) else value.text = 'ready' end
            consume(value)
        end
        "#,
    );
}

#[test]
fn required_fields_at_use_observe_the_final_write() {
    assert_contract(
        r#"
        ---@param value {text: string}
        local function consume(value) return value.text end

        local present = {text = 'initial'}
        present.text, present.text = 'ready', nil
        consume(present)

        local absent = {text = 'initial'}
        absent.text, absent.text = nil, 'ready'
        consume(absent) -- Error: Lua stores the leftmost target last.

        ---@return string?
        local function maybe() return nil end
        local optional = {text = maybe()}
        optional.text = 'ready'
        consume(optional)
        "#,
    );
}

#[test]
fn field_assertions_do_not_disable_inferred_table() {
    assert_contract(
        r#"
        local value = {count = 1 --[[@as integer]]}
        ---@type {text: string}
        local record = value -- Error: text is absent at this use.
        value.text = 'late' -- An earlier use does not restrict definitions.

        local built = {text = 'hello' --[[@as string]]}
        built.count = 1
        ---@type {text: string, count: integer}
        local record = built
        built.extra = 1
        "#,
    );
}
