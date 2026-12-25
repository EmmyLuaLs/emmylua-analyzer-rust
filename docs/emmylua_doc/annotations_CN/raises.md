# @raises - 抛出错误文档

记录函数在调用 `error()` 或触发运行时错误时可能抛出的错误类型。

## 语法

```lua
---@raises <类型> [描述]
---@raises <类型> # 描述
```

- 该注解可重复使用：每种错误类型或错误条件写一行。
- `<类型>` 是必需的。如果抛出的值未知或可以是任意值，使用 `any`。
- 描述是可选的，会显示在生成的文档中，支持 Markdown 和续行，与 `@return` 相同。
- `@raises` 仅用于文档目的：不会改变类型推断，也不会添加诊断。

## 示例

```lua
-- 简单的错误消息
---@param value number
---@return number
---@raises string # 当 `value` 为负数时
function sqrtChecked(value)
    if value < 0 then
        error("value must be non-negative")
    end
    return math.sqrt(value)
end

-- 多种错误类型
---@class ParseError
---@field code integer
---@field message string

---@param text string
---@return table
---@raises string # 当 `text` 为空时
---@raises ParseError # 当输入格式错误时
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

-- 未知 / 任意错误值
---@param callback fun()
---@raises any # 由 `callback` 抛出的错误会继续传播
function run(callback)
    callback()
end

-- 只有 @raises，没有 @param 或 @return
---@raises string # 总是失败
function fail()
    error("failed")
end
```

## `@raises` 与 `@return_overload` 的区别

使用 `@raises` 表示通过 `error()` **抛出**的错误。当函数**返回**错误值，且调用方
需要检查返回元组时，使用 `@return_overload`：

```lua
-- 失败时抛出错误
---@raises string # 当文件无法打开时
function read_config(path) end

-- 失败时返回 nil 和错误信息
---@return_overload string contents
---@return_overload nil, string err
function try_read_config(path) end
```

## 特性

1. **结构化的抛出错误文档**
2. **一个函数可记录多种错误类型**
3. **描述支持 Markdown 和续行**
4. **支持 Markdown、HTML 和 JSON 文档生成**
5. **不改变运行时或类型推断行为**
