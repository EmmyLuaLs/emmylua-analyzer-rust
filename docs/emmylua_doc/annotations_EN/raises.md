# @raises - Thrown Error Documentation

Document the error types a function may throw when it calls `error()` or raises
a runtime error.

## Syntax

```lua
---@raises <type> [description]
---@raises <type> # description
```

- The annotation is repeatable: add one line for each distinct error type or
  error condition.
- `<type>` is required. Use `any` when the thrown value is unknown or can be
  arbitrary.
- The optional description is rendered in generated documentation and supports
  Markdown and continuation lines, like `@return`.
- `@raises` is documentation-only: it does not change type inference and does
  not add diagnostics.

## Examples

```lua
-- Simple thrown message
---@param value number
---@return number
---@raises string # when `value` is negative
function sqrtChecked(value)
    if value < 0 then
        error("value must be non-negative")
    end
    return math.sqrt(value)
end

-- Multiple error types
---@class ParseError
---@field code integer
---@field message string

---@param text string
---@return table
---@raises string # when `text` is empty
---@raises ParseError # when the input is malformed
function parse(text)
    if text == "" then
        error("empty input")
    end
    local result, err = decode(text)
    if not result then
        error({ code = 1, message = err })
    end
    return result
end

-- Unknown / arbitrary error value
---@param callback fun()
---@raises any # errors raised by `callback` are propagated
function run(callback)
    callback()
end

-- Only @raises, without @param or @return
---@raises string # always fails
function fail()
    error("failed")
end
```

## `@raises` vs `@return_overload`

Use `@raises` for errors **thrown** with `error()`. Use `@return_overload` when
the function **returns** an error value and the caller is expected to inspect
the return tuple:

```lua
-- Throws on failure
---@raises string # when the file cannot be opened
function read_config(path) end

-- Returns nil plus an error on failure
---@return_overload string contents
---@return_overload nil, string err
function try_read_config(path) end
```

## Features

1. **Structured thrown-error documentation**
2. **Multiple error types per function**
3. **Descriptions with Markdown and continuation lines**
4. **Markdown, HTML and JSON doc generation**
5. **No runtime or type-inference changes**
