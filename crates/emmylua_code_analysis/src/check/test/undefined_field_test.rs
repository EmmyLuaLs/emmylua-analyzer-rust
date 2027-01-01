#[cfg(test)]
mod test {
    use std::{ops::Deref, sync::Arc};

    use crate::{DiagnosticCode, VirtualWorkspace};

    #[test]
    fn flag_values_do_not_own_the_runtime_table_fields() {
        use crate::check::test::{check_source, count_by_code};
        let diagnostics = check_source(
            r#"
            ---@enum (flags) Mode
            local Bits = { Read = 1 }
            ---@alias Also Mode
            ---@param mask Mode
            ---@param alias Also
            local function f(mask, alias)
                return mask.Read, alias.Read, Bits.Read
            end
        "#,
        );
        assert_eq!(
            count_by_code(&diagnostics, DiagnosticCode::UndefinedField),
            2
        );
    }

    #[test]
    fn flag_values_are_numeric_keys() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@enum (flags) Mode
                local Bits = { Read = 1, Write = 4 }
                ---@param items string[]
                ---@param names table<integer, string>
                ---@param numbers table<number, string>
                ---@param value Mode
                local function lookup(items, names, numbers, value)
                    local key = Bits.Read
                    return items[Bits.Read], names[Bits.Read | Bits.Write], numbers[key], items[value]
                end
            "#,
        ));
    }

    #[test]
    fn test_1() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@alias std.NotNull<T> T - ?

                ---@generic V
                ---@param t {[any]: V}
                ---@return fun(tbl: any):int, std.NotNull<V>
                function ipairs(t) end

                ---@type {[integer]: string|table}
                local a = {}

                for i, extendsName in ipairs(a) do
                    print(extendsName.a)
                end
            "#
        ));
    }

    #[test]
    fn test() {
        let mut ws = VirtualWorkspace::new();
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@class diagnostic.test3
                ---@field private a number

                ---@type diagnostic.test3
                local test = {}

                local b = test.b
            "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@class diagnostic.test3
                ---@field private a number
                local Test3 = {}

                local b = Test3.b
            "#
        ));
    }

    #[test]
    fn test_enum() {
        let mut ws = VirtualWorkspace::new();
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@enum diagnostic.enum
                local Enum = {
                    A = 1,
                }

                local enum_b = Enum["B"]
            "#
        ));
    }
    #[test]
    fn test_issue_194() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            local a ---@type 'A'
            local _ = a:lower()
            "#
        ));
    }

    #[test]
    fn test_issue_917() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@alias Required917<T> { [K in keyof T]: T[K]; }

                ---@alias SomeMap917 { some_int?: integer, some_str?: string }

                ---@type Required917<SomeMap917>
                local a

                local _ = a.some_int
            "#
        ));
    }

    #[test]
    fn test_adjacent_alias_generic_scope_for_mapped_type() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::InjectField,
            r#"
                ---@alias AA<T> true
                ---@alias FakePartial<T> {[P in keyof T]?: T[P]; }

                ---@type FakePartial<{[1]:boolean}>
                local tmp
                tmp[1] = nil
            "#
        ));
    }

    #[test]
    fn test_any_key() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@class LogicalOperators
                local logicalOperators <const> = {}

                ---@param key any
                local function test(key)
                    print(logicalOperators[key])
                end
            "#
        ));
    }

    #[test]
    fn test_class_key_to_class_key() {
        let mut ws = VirtualWorkspace::new();

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                --- @type table<string, integer>
                local FUNS = {}

                ---@class D10.AAA

                ---@type D10.AAA
                local Test1

                local a = FUNS[Test1]
            "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@generic K, V
                ---@param t table<K, V> | V[] | {[K]: V}
                ---@return fun(tbl: any):K, std.NotNull<V>
                local function pairs(t) end

                ---@class D11.AAA
                ---@field name string
                ---@field key string
                local AAA = {}

                ---@type D11.AAA
                local a

                for k, v in pairs(AAA) do
                    if not a[k] then
                        -- a[k] = v
                    end
                end
            "#
        ));
    }

    #[test]
    fn test_2() {
        let mut ws = VirtualWorkspace::new();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                local function sortCallbackOfIndex()
                    ---@type table<string, integer>
                    local indexMap = {}
                    return function(v)
                        return -indexMap[v]
                    end
                end
            "#
        ));
    }

    #[test]
    fn test_index_key_define() {
        let mut ws = VirtualWorkspace::new();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                local Flags = {
                    A = {},
                }

                ---@class (constructor) RefImpl
                local a = {
                    [Flags.A] = true,
                }

                print(a[Flags.A])
            "#
        ));
    }

    #[test]
    fn test_issue_292() {
        let mut ws = VirtualWorkspace::new();

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            --- @type {head:string}[]?
            local b
            ---@diagnostic disable-next-line: need-check-nil
            _ = b[1].head == 'b'
            "#
        ));
    }

    #[test]
    fn test_issue_317() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                --- @class A
                --- @field [string] string
                --- @field [integer] integer
                local foo = {}

                local bar = foo[1]
            "#
        ));
    }

    #[test]
    fn test_issue_345() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                --- @class C
                --- @field a string
                --- @field b string

                local scope --- @type 'a'|'b'

                local m --- @type C

                a = m[scope]
        "#
        ));
        let ty = ws.expr_ty("a");
        let expected = ws.ty("string");
        assert_eq!(ty, expected);
    }

    #[test]
    fn test_index_key_by_string() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@enum (key) K1
            local apiAlias = {
                Unit         = 'unit_entity',
            }

            ---@type string?
            local cls
            local a = apiAlias[cls]
        "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@enum (key) K2
            local apiAlias = {
                Unit         = 'unit_entity',
            }

            ---@type string?
            local cls
            local a = apiAlias["1" .. cls]
        "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@enum K3
            local apiAlias = {
                Unit         = 'unit_entity',
            }

            ---@type string?
            local cls
            local a = apiAlias["Unit1"]
        "#
        ));
    }

    #[test]
    fn test_unknown_type() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                local function test(...)
                    local args = { ... }
                    local a = args[1]
                end
        "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::InjectField,
            r#"
                local function test(...)
                    local args = { ... }
                    args[1] = 1
                end
        "#
        ));
    }

    #[test]
    fn test_g() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                print(_G['game_lua_files'])
        "#
        ));
    }

    #[test]
    fn test_def() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::InjectField,
            r#"
                ---@class ECABind
                Bind = {}

                ---@class ECAFunction
                ---@field call_name string
                local M = {}

                ---@param func function
                function M:call(func)
                    Bind[self.call_name] = function(...)
                        return
                    end
                end
        "#
        ));
    }

    #[test]
    fn test_enum_1() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@enum (key) UnitAttr
                local UnitAttr = {
                    ['hp_cur'] = 'hp_cur',
                    ['mp_cur'] = 1,
                }

                ---@param name UnitAttr
                local function get(name)
                    local a = UnitAttr[name]
                end
        "#
        ));
    }

    #[test]
    fn test_enum_2() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@enum AbilityType
            local AbilityType = {
                HIDE    = 0,
                NORMAL  = 1,
                ['隐藏'] = 0,
                ['普通'] = 1,
            }

            ---@alias AbilityTypeAlias
            ---| '隐藏'
            ---| '普通'


            ---@param name AbilityType | AbilityTypeAlias
            local function get(name)
                local a = AbilityType[name]
            end
        "#
        ));
    }

    #[test]
    fn test_enum_3() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@enum (key) PlayerAttr
            local PlayerAttr = {}

            ---@param key PlayerAttr
            local function add(key)
                local a = PlayerAttr[key]
            end
        "#
        ));
    }

    #[test]
    fn test_enum_alias() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@enum EA
                A = {
                    ['GAME_INIT'] = "ET_GAME_INIT",
                }

                ---@enum EB
                B = {
                    ['GAME_PAUSE'] = "ET_GAME_PAUSE",
                }

                ---@alias EventName EA | EB

                ---@class Event
                local event = {}
                event.ET_GAME_INIT = {}
                event.ET_GAME_PAUSE = {}


                ---@param name EventName
                local function test(name)
                    local a = event[name]
                end
        "#
        ));
    }

    #[test]
    fn test_userdata() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@type any
            local value
            local tp = type(value)

            if tp == 'userdata' then
                ---@cast value userdata
                if value['type'] then
                end
            end
        "#
        ));
    }

    #[test]
    fn test_has_nil() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"

                ---@type table<string, boolean>
                local includedNameMap = {}

                ---@param name? string
                local function a(name)
                    if not includedNameMap[name] then
                    end
                end
        "#
        ));
    }

    #[test]
    fn test_super_integer() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@type table<integer, string>
            local t = {}

            ---@class NewKey: integer

            ---@type NewKey
            local key = 1

            local a = t[key]

        "#
        ));
    }

    #[test]
    fn test_generic_super() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@generic Super: string
            ---@param super? `Super`
            local function declare(super)
                ---@type table<string, string>
                local config

                local superClass = config[super]
            end
        "#
        ));
    }

    #[test]
    fn test_generic_constraint_unknown_field() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@class Animal
            ---@field name string
            ---@field age integer

            ---@generic T: Animal
            ---@param animal T
            ---@return T
            function checkAnimal(animal)
                local a = animal.name
            end
        "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@class Animal
            ---@field name string
            ---@field age integer

            ---@generic T: Animal
            ---@param animal T
            ---@return T
            function checkAnimal(animal)
                local a = animal.test
            end
        "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@generic T
            ---@param value T
            local function checkValue(value)
                local a = value.test
            end
        "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@generic K: string
            ---@param key K
            local function readStringKey(key)
                ---@type table<string, string>
                local values
                local value = values[key]
            end
        "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@generic K: string
            ---@param key K
            local function readIntegerKey(key)
                ---@type table<integer, string>
                local values
                local value = values[key]
            end
        "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@generic K
            ---@param key K
            local function readUnknownKey(key)
                ---@type table<integer, string>
                local values
                local value = values[key]
            end
        "#
        ));
    }

    #[test]
    fn test_ref_field() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@enum ReactiveFlags
                local ReactiveFlags = {
                    IS_REF = { '<IS_REF>' },
                }
                local IS_REF = ReactiveFlags.IS_REF

                ---@class ObjectRefImpl
                local ObjectRefImpl = {}

                function ObjectRefImpl.new()
                    ---@class (constructor) ObjectRefImpl
                    local self = {
                        [IS_REF] = true, -- 标记为ref
                    }
                end

                ---@param a ObjectRefImpl
                local function name(a)
                    local c = a[IS_REF]
                end
        "#
        ));
    }

    #[test]
    fn test_string_add_enum_key() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@class py.GameAPI
                GameAPI = {}

                function GameAPI.get_kv_pair_value_unit_entity(handle, key) end

                function GameAPI.get_kv_pair_value_unit_name() end

                ---@enum(key) KV.SupportTypeEnum
                local apiAlias = {
                    Unit         = 'unit_entity',
                    UnitKey      = 'unit_name',
                }

                ---@param lua_type 'boolean' | 'number' | 'integer' | 'string' | 'table' | KV.SupportTypeEnum
                ---@return any
                local function kv_load_from_handle(lua_type)
                    local alias = apiAlias[lua_type]
                    local api = GameAPI['get_kv_pair_value_' .. alias]
                end
        "#
        ));
    }

    #[test]
    fn test_global_arg_override() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();
        let mut emmyrc = ws.analysis.emmyrc.deref().clone();
        emmyrc.strict.meta_override_file_define = false;
        ws.analysis.update_config(Arc::new(emmyrc));

        ws.def(
            r#"
        ---@class py.Dict

        ---@return py.Dict
        local function lua_get_start_args() end

        ---@type table<string, string>
        arg = lua_get_start_args()
        "#,
        );
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            local function isDebuggerValid()
                if arg['lua_multi_mode'] == 'true' then
                end
            end
        "#
        ));
    }

    #[test]
    fn test_if_1() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@type table<int, string>
            local arg = {}
            if arg['test'] == 'true' then
            end
        "#
        ));
    }

    #[test]
    fn test_enum_field_1() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
                ---@enum Enum
                local Enum = {
                    a = 1,
                }
        "#,
        );
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@param p Enum
                function func(p)
                    local x1 = p.a
                end
        "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@param p Enum
                function func(p)
                    local x1 = p
                    local x2 = x1.a
                end
        "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@param p Enum
                function func(p)
                    local x1 = p
                    local x2 = x1
                    local x3 = x2.a
                end
        "#
        ));
    }

    #[test]
    fn test_if_custom_type_1() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
                ---@enum Flags
                Flags = {
                    b = 1
                }
            "#,
        );
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"

                if Flags.a then
                end
        "#
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"

                if Flags['a'] then
                end
        "#
        ));
    }

    #[test]
    fn test_if_custom_type_2() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
                ---@class Flags
                ---@field a number
                Flags = {}
            "#,
        );

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                if Flags.b then
                end
        "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                if Flags["b"] then
                end
        "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@type string
                local a
                if Flags[a] then
                end
        "#
        ));

        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@type string
                local c
                if Flags[c] then
                end
        "#
        ));
    }

    #[test]
    fn test_export() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file(
            "a.lua",
            r#"
            local export = {}

            return export
            "#,
        );
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            local a = require("a")
            a.func()
            "#,
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            local a = require("a").ABC
            "#,
        ));

        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            local export = {}

            export.aaa()

            return export

            "#,
        ));
    }

    #[test]
    fn test_keyof_type() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
        ---@class SuiteHooks
        ---@field beforeAll string

        ---@type SuiteHooks
        hooks = {}

        ---@type keyof SuiteHooks
        name = "beforeAll"
            "#,
        );
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
        local a = hooks[name]
        "#
        ));
    }

    #[test]
    fn test_issue_1018() {
        let mut ws = VirtualWorkspace::new();
        ws.def(
            r#"
            ---@alias TypeGuard<T> boolean

            ---@class MyClass
            ---@class MyInheritedClass : MyClass
            ---@field test fun(): void

            ---@param instance MyClass
            ---@return TypeGuard<MyInheritedClass>
            function typeguard(instance)
                return true
            end


            "#,
        );
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@type MyClass
            local instance = {}
            if typeguard(instance) then
                instance:test()
            end
        "#
        ));
    }

    #[test]
    fn test_intersection_array_index_access() {
        let mut ws = VirtualWorkspace::new_with_init_std_lib();

        // Accessing [1] on an intersection type containing an array should not report undefined-field
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            function test(...)
                local values = table.pack(...)
                local e = values[1]
            end
            "#
        ));

        // Explicit intersection type annotation
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
            ---@type integer[] & { n: integer }
            local values
            local e = values[1]
            "#
        ));
    }

    #[test]
    fn test_array_index_with_integer_literal_union() {
        let mut ws = VirtualWorkspace::new();
        let code = r#"
            ---@alias IntegerPartIndex
            ---| 1
            ---| 2

            ---@alias NumericPartIndex
            ---| 1
            ---| number

            local parts --- @type string[]
            local id --- @type 1|2
            local alias_id --- @type IntegerPartIndex
            local numeric_id --- @type NumericPartIndex
            result = parts[id]
            alias_result = parts[alias_id]
            numeric_result = parts[numeric_id]
            "#;

        assert!(ws.has_no_diagnostic(DiagnosticCode::UndefinedField, code));
        assert_eq!(ws.expr_ty("result"), ws.ty("string?"));
        assert_eq!(ws.expr_ty("alias_result"), ws.ty("string?"));
        assert_eq!(ws.expr_ty("numeric_result"), ws.ty("string?"));
    }

    #[test]
    fn test_table_generic_value_with_thread_key() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@class Box<T>
                ---@field value T

                ---@class Container
                ---@field items table<thread, Box<unknown>?>
                local Container = {}

                ---@param co thread
                function Container:get(co)
                    local item = self.items[co]
                    return item
                end
            "#
        ));
    }

    #[test]
    fn test_table_generic_value_with_boolean_key() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@class Box<T>
                ---@field value T

                ---@class Container
                ---@field items table<boolean, Box<unknown>?>
                local Container = {}

                ---@param key boolean
                function Container:get(key)
                    local item = self.items[key]
                    return item
                end
            "#
        ));
    }

    #[test]
    fn test_alias_member_lookup_class_alias() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@class Foo
                ---@field x number

                ---@alias FooAlias Foo

                ---@type FooAlias
                local foo
                local _ = foo.x
            "#
        ));
    }

    #[test]
    fn test_alias_member_lookup_object_alias() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@alias ObjAlias { x: number }

                ---@type ObjAlias
                local foo
                local _ = foo.x
            "#
        ));
    }

    #[test]
    fn test_alias_member_lookup_reports_missing() {
        let mut ws = VirtualWorkspace::new();
        assert!(!ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@class Foo
                ---@field x number

                ---@alias FooAlias Foo

                ---@type FooAlias
                local foo
                local _ = foo.missing
            "#
        ));
    }

    #[test]
    fn test_alias_member_lookup_unknown_any() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@alias Anything unknown

                ---@type Anything
                local a
                local _ = a.foo
            "#
        ));
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@alias Anything any

                ---@type Anything
                local a
                local _ = a.foo
            "#
        ));
    }

    #[test]
    fn test_alias_member_lookup_generic_alias() {
        let mut ws = VirtualWorkspace::new();
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@class Box
                ---@field value string

                ---@alias GenericBox<T> Box

                ---@type GenericBox<number>
                local box
                local _ = box.value
            "#
        ));
    }

    #[test]
    fn test_alias_member_lookup_cross_file() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file(
            "types.lua",
            "---@class Foo
---@field x number
---@alias FooAlias Foo",
        );
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                ---@type FooAlias
                local foo
                local _ = foo.x
            "#
        ));
    }

    #[test]
    fn test_global_runtime_class_members_cross_file() {
        let mut ws = VirtualWorkspace::new();
        ws.def_file(
            "player_api.lua",
            "---@meta
---@class _KLuaPlayer
_KLuaPlayer = {}
---@param szMsg string
function _KLuaPlayer.Msg(szMsg) end",
        );
        ws.def_file("alias.lua", "---@alias KLuaPlayer _KLuaPlayer");
        ws.def_file(
            "kplayer.lua",
            "---@class KPlayer
KPlayer = {}
---@return KLuaPlayer
function KPlayer.GetPlayerObjById() end",
        );
        assert!(ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
                local pPlayer = KPlayer.GetPlayerObjById()
                pPlayer.Msg("hello")
            "#
        ));
    }
}

#[googletest::gtest]
fn enum_runtime_cross_file_global_members() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    use googletest::prelude::*;
    let mut ws = VirtualWorkspace::new();
    ws.def_file(
        "constants.lua",
        r#"
        ---@enum transport.DistanceResult
        DISTANCE_RESULT = { AVAILABLE = 0, UNREACHABLE = -2 }
    "#,
    );
    assert_that!(
        ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
        local a = DISTANCE_RESULT.UNREACHABLE
        local b = DISTANCE_RESULT['AVAILABLE']
        return a, b
    "#
        ),
        eq(true)
    );
    assert_that!(
        ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            "return DISTANCE_RESULT.TYPO"
        ),
        eq(false)
    );
}

#[googletest::gtest]
fn enum_runtime_cross_file_values_are_not_runtime_tables() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    use googletest::prelude::*;
    let mut ws = VirtualWorkspace::new();
    ws.def_file(
        "constants.lua",
        r#"
        ---@enum transport.DistanceResult
        DISTANCE_RESULT = { AVAILABLE = 0, UNREACHABLE = -2 }
        ---@type transport.DistanceResult
        CURRENT_DISTANCE = DISTANCE_RESULT.AVAILABLE
    "#,
    );
    for source in [
        "return CURRENT_DISTANCE.UNREACHABLE",
        "---@param result transport.DistanceResult\nlocal function f(result) return result.UNREACHABLE end",
        "---@type transport.DistanceResult\nlocal DISTANCE_RESULT = 0\nreturn DISTANCE_RESULT.UNREACHABLE",
    ] {
        assert_that!(
            ws.has_no_diagnostic(DiagnosticCode::UndefinedField, source),
            eq(false),
            "{source}"
        );
    }
}

#[googletest::gtest]
fn enum_runtime_same_file_local_members() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    use googletest::prelude::*;
    for name in ["LocalEnum", "Alias"] {
        let mut ws = VirtualWorkspace::new();
        let declaration =
            format!("---@enum LocalEnum\nlocal {name} = {{READY = 1, STOPPED = -2}}\n");
        assert_that!(
            ws.has_no_diagnostic(
                DiagnosticCode::UndefinedField,
                &format!(
                    "{declaration} local a = {name}.READY\nif {name}['STOPPED'] then return a end"
                )
            ),
            eq(true),
            "{name}"
        );
        assert_that!(
            ws.has_no_diagnostic(
                DiagnosticCode::UndefinedField,
                &format!("{declaration} if {name}['TYPO'] then return end")
            ),
            eq(false),
            "{name}"
        );
    }
}

#[googletest::gtest]
fn array_append_after_unrelated_declarations() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    use googletest::prelude::*;
    let sources = [
        // No declaration at all: the baseline must stay clean.
        r#"
        local info = {}
        info[#info + 1] = ''
    "#,
        // A class declared earlier must not leak onto later table literals.
        r#"
        ---@class SomeClass
        ---@field name string
        local SomeClass = {}
        local function new() return SomeClass end

        local info = {}
        info[#info + 1] = ''
    "#,
        // An alias declared earlier must not leak either.
        r#"
        ---@alias NameList string[]
        local function names() return {} end

        local info = {}
        info[#info + 1] = ''
    "#,
        // The reported real-world shape: alias declared right above an unrelated table.
        r#"
        ---@alias Hint string
        local Hints = {}

        local info = {}
        info[#info + 1] = ''
        local _ = info[#info]
    "#,
    ];
    for source in sources {
        let mut ws = VirtualWorkspace::new();
        assert_that!(
            ws.has_no_diagnostic(DiagnosticCode::UndefinedField, source),
            eq(true),
            "{source}"
        );
    }
}

#[googletest::gtest]
fn class_binds_by_doc_comment_ownership_not_name() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    use googletest::prelude::*;
    let mut ws = VirtualWorkspace::new();
    assert_that!(
        ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
        ---@class Item
        ---@field a number
        local unit = {}
        local _ = unit.typo
    "#
        ),
        eq(false)
    );
    let mut ws = VirtualWorkspace::new();
    assert_that!(
        ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
        ---@class Item
        ---@field a number
        local unit = {}
        local _ = unit.a
    "#
        ),
        eq(true)
    );
}

#[googletest::gtest]
fn enum_runtime_cross_file_dynamic_and_conditional_keys() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    use googletest::prelude::*;
    let mut ws = VirtualWorkspace::new();
    ws.def_file("constants.lua", "---@enum Status\nSTATUS = { READY = 1 }");
    assert_that!(
        ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"
        ---@param key string
        local function get(key) return STATUS[key] end
        if STATUS['READY'] then return get('READY') end
    "#
        ),
        eq(true)
    );
    assert_that!(
        ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            "if STATUS['TYPO'] then return end"
        ),
        eq(false)
    );
}

#[test]
fn enum_table_defined_by_generic_constructor_in_other_file() {
    use crate::{DiagnosticCode, VirtualWorkspace};

    let mut ws = VirtualWorkspace::new();
    ws.def_file(
        "helper.lua",
        r#"---@generic T
---@param input T
---@return T
function identity(input)
end
"#,
    );
    assert!(
        ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"---@enum Kind
local Kind = identity {
    first = 123,
}
local value = Kind.first
"#
        ),
        "enum fields declared in another file must be resolvable"
    );
}

#[test]
fn enum_table_defined_by_generic_constructor_in_same_file() {
    use crate::{DiagnosticCode, VirtualWorkspace};

    let mut ws = VirtualWorkspace::new();
    assert!(
        ws.has_no_diagnostic(
            DiagnosticCode::UndefinedField,
            r#"---@generic T
---@param input T
---@return T
function identity(input)
end
---@enum Kind
local Kind = identity {
    first = 123,
}
local value = Kind.first
"#
        ),
        "enum fields declared in the same file must be resolvable"
    );
}

#[test]
fn global_enum_table_defined_by_generic_constructor_in_other_file() {
    use crate::{DiagnosticCode, VirtualWorkspace};

    let mut ws = VirtualWorkspace::new();
    ws.def_file(
        "constants.lua",
        r#"---@generic T
---@param input T
---@return T
function identity(input)
end
---@enum Kind
Kind = identity {
    first = 1,
}
"#,
    );
    assert!(
        ws.has_no_diagnostic(DiagnosticCode::UndefinedField, "local value = Kind.first\n"),
        "global enum fields declared in another file must be resolvable"
    );
}

#[test]
fn required_table_field_keeps_value_type_in_call_argument() {
    use crate::{DiagnosticCode, VirtualWorkspace};

    let mut ws = VirtualWorkspace::new();
    ws.def_file(
        "module.lua",
        r#"local data = {
    first = 1,
    second = 2,
}
return data
"#,
    );
    assert!(
        ws.has_no_diagnostic(
            DiagnosticCode::ParamTypeMismatch,
            r#"local data = require("module")
---@param a integer
---@param b integer
local function take(a, b)
end
take(data.first, data.second)
"#
        ),
        "module table fields must keep their integer type as call arguments"
    );
}

#[test]
fn class_definition_table_allows_cross_file_field_definition() {
    use crate::{DiagnosticCode, VirtualWorkspace};

    let mut ws = VirtualWorkspace::new();
    ws.def_file(
        "defs.lua",
        r#"---@class Sample
sample = {}
sample.first = 1
"#,
    );
    assert!(
        ws.has_no_diagnostic(DiagnosticCode::InjectField, "sample.second = 2\n"),
        "a class definition table may gain fields from another file"
    );
}

#[test]
fn function_returned_class_reference_rejects_new_field() {
    use crate::{DiagnosticCode, VirtualWorkspace};

    let mut ws = VirtualWorkspace::new();
    assert!(
        !ws.has_no_diagnostic(
            DiagnosticCode::InjectField,
            r#"---@class Sample
---@return Sample
local function make()
end
local value = make()
value.extra = 1
"#
        ),
        "a function-returned class reference must not gain new fields"
    );
}

#[test]
fn inferred_function_return_of_class_table_is_a_reference() {
    use crate::{DiagnosticCode, VirtualWorkspace};

    let mut ws = VirtualWorkspace::new();
    assert!(
        !ws.has_no_diagnostic(
            DiagnosticCode::InjectField,
            r#"---@class Sample
local sample = {}
sample.first = 1
local function make()
    return sample
end
local value = make()
value.extra = 2
"#
        ),
        "returning a class definition table through a function produces a reference"
    );
}

#[test]
fn enum_definition_table_members_resolve_across_files() {
    use crate::{LuaType, VirtualWorkspace};

    for (helper, definition) in [
        ("", "---@enum Choice\nchoice = { first = 13 }\n"),
        (
            "---@generic T\n---@param entries T\n---@return T\nfunction makeEnum(entries) end\n",
            "---@enum Choice\nchoice = makeEnum { first = 13 }\n",
        ),
        (
            "function makeEnum(entries) end\n",
            "---@enum Choice\nchoice = makeEnum { first = 13 }\n",
        ),
    ] {
        let mut ws = VirtualWorkspace::new();
        if !helper.is_empty() {
            ws.def_file("helper.lua", helper);
        }
        ws.def_file("defs.lua", definition);
        let ty = ws.expr_ty("choice.first");
        assert!(
            matches!(ty, LuaType::IntegerConst(13)),
            "enum definition table member must resolve across files: {definition}: {ty:?}"
        );
    }
}

#[test]
fn member_assigned_enum_and_class_definition_fields_resolve() {
    use crate::{LuaType, VirtualWorkspace};

    let mut ws = VirtualWorkspace::new();
    ws.def(
        r#"local registry = {}
---@enum Choice
registry.Choice = {
    first = 13,
}
---@class Entry
registry.Entry = {
    name = "entry",
}
enum_value = registry.Choice.first
class_field = registry.Entry.name
"#,
    );
    assert_eq!(ws.expr_ty("enum_value"), LuaType::IntegerConst(13));
    assert!(matches!(ws.expr_ty("class_field"), LuaType::StringConst(_)));
}

/// An enum value keys a `table<K,V>` or `V[]` whose `K` its values fit, as it fits a
/// param of type `K` (an integer enum is an `integer`, a `(key)` enum a `string`).
#[googletest::gtest]
fn enum_value_keys_a_table_of_its_base_type() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    use googletest::prelude::*;
    let mut ws = VirtualWorkspace::new();
    let decls = r#"
        ---@enum ek.E
        local E = { A = 0, B = 1 }
        ---@enum (key) ek.K
        local K = { P = 1, Q = 2 }
        ---@type table<integer, string>
        local ints = {}
        ---@type table<number, string>
        local nums = {}
        ---@type table<string, integer>
        local strs = {}
        ---@type string[]
        local arr = {}
        ---@type table<string,integer> | table<integer,string>
        local both = {}
        ---@type ek.E
        local e
        ---@type ek.K
        local k
    "#;
    for read in ["ints[e]", "nums[e]", "strs[k]", "arr[e]", "both[e]"] {
        expect_that!(
            ws.has_no_diagnostic(
                DiagnosticCode::UndefinedField,
                &format!("{decls}\nreturn {read}")
            ),
            eq(true),
            "{read}"
        );
    }
}

/// Guard: an enum whose values do not fit the table's key is still reported.
#[googletest::gtest]
fn enum_value_of_another_base_type_is_still_an_undefined_key() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    use googletest::prelude::*;
    let mut ws = VirtualWorkspace::new();
    let decls = r#"
        ---@enum ek2.E
        local E = { A = 0, B = 1 }
        ---@enum ek2.S
        local S = { X = 'x', Y = 'y' }
        ---@enum ek2.M
        local M = { A = 0, B = 'b' }
        ---@type table<integer, string>
        local ints = {}
        ---@type table<string, integer>
        local strs = {}
        ---@type string[]
        local arr = {}
        ---@type ek2.E
        local e
        ---@type ek2.S
        local s
        ---@type ek2.M
        local m
    "#;
    for read in ["ints[s]", "strs[e]", "arr[s]", "ints[m]"] {
        expect_that!(
            ws.has_no_diagnostic(
                DiagnosticCode::UndefinedField,
                &format!("{decls}\nreturn {read}")
            ),
            eq(false),
            "{read}"
        );
    }
}

/// A class whose base is `string` keys a `table<string,V>` the way `test_super_integer`'s
/// `---@class NewKey: integer` keys a `table<integer,V>`: through its base, transitively.
#[googletest::gtest]
fn named_key_keys_a_table_of_its_base_type() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    use googletest::prelude::*;
    let mut ws = VirtualWorkspace::new();
    let decls = r#"
        ---@class nk.Name: string
        ---@class nk.SubName: nk.Name
        ---@class nk.Id: integer
        ---@type table<string, integer>
        local strs = {}
        ---@type table<integer, string>
        local ints = {}
        ---@type string[]
        local arr = {}
        ---@type nk.Name
        local n
        ---@type nk.SubName
        local sn
        ---@type nk.Id
        local i
    "#;
    for read in ["strs[n]", "strs[sn]", "ints[i]", "arr[i]"] {
        expect_that!(
            ws.has_no_diagnostic(
                DiagnosticCode::UndefinedField,
                &format!("{decls}\nreturn {read}")
            ),
            eq(true),
            "{read}"
        );
    }
}

/// The named-key guard: a class whose base does not fit the table's key is still reported.
#[googletest::gtest]
fn named_key_of_another_base_type_is_still_an_undefined_key() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    use googletest::prelude::*;
    let mut ws = VirtualWorkspace::new();
    let decls = r#"
        ---@class nk2.Name: string
        ---@class nk2.Id: integer
        ---@class nk2.Plain
        ---@type table<string, integer>
        local strs = {}
        ---@type table<integer, string>
        local ints = {}
        ---@type string[]
        local arr = {}
        ---@type nk2.Name
        local n
        ---@type nk2.Id
        local i
        ---@type nk2.Plain
        local p
    "#;
    for read in ["ints[n]", "arr[n]", "strs[i]", "strs[p]", "ints[p]"] {
        expect_that!(
            ws.has_no_diagnostic(
                DiagnosticCode::UndefinedField,
                &format!("{decls}\nreturn {read}")
            ),
            eq(false),
            "{read}"
        );
    }
}

/// Guard: the `is_compatible` fallback does not widen plain scalar keys. A key of the other
/// scalar type is still reported, and literal or alias keys of the right type still pass.
#[googletest::gtest]
fn scalar_key_fit_is_unchanged_by_the_compatibility_fallback() {
    use crate::{DiagnosticCode, VirtualWorkspace};
    use googletest::prelude::*;
    let mut ws = VirtualWorkspace::new();
    let decls = r#"
        ---@type table<integer, string>
        local ints = {}
        ---@type table<string, integer>
        local strs = {}
        ---@type string[]
        local arr = {}
        ---@type string
        local s
        ---@type integer
        local i
        ---@type number
        local n
        ---@alias sk.Lit "a"|"b"
        ---@type sk.Lit
        local lit
        ---@alias sk.N 1|2
        ---@type sk.N
        local ln
    "#;
    let reported = [
        r#"ints["1"]"#,
        "ints[s]",
        "strs[1]",
        "strs[i]",
        "strs[n]",
        "arr[s]",
        r#"arr["x"]"#,
    ];
    let accepted = ["strs[lit]", "ints[ln]", "arr[ln]", "arr[n]"];
    for (reads, ok) in [(&reported[..], false), (&accepted[..], true)] {
        for read in reads {
            expect_that!(
                ws.has_no_diagnostic(
                    DiagnosticCode::UndefinedField,
                    &format!("{decls}\nreturn {read}")
                ),
                eq(ok),
                "{read}"
            );
        }
    }
}
