package index

import (
	"strings"
	"testing"
)

func TestLanguageLuau(t *testing.T) {
	for p, want := range map[string]string{
		"src/shared/Util.luau":        "Luau",
		"src/server/Main.server.luau": "Luau",
		"src/client/Input.client.lua": "Lua",
		"src/shared/Util.spec.luau":   "Luau",
		"src/shared/UPPER.LUAU":       "Luau",
	} {
		if got := Language(p); got != want {
			t.Errorf("Language(%q) = %q, want %q", p, got, want)
		}
	}
	if !IsCodeLanguage("Luau") {
		t.Error("Luau must be a code language")
	}
	if !IsTestPath("src/shared/Util.spec.luau") || !IsTestPath("src/Inventory.test.lua") {
		t.Error("Roblox spec/test naming should be recognized")
	}
}

func TestLuauExtraction(t *testing.T) {
	src := `--!strict
local ReplicatedStorage = game:GetService("ReplicatedStorage")
local Signal = require(ReplicatedStorage.Packages.Signal)
local Config = require(script.Parent.Config)
local Remotes = require(game:GetService("ReplicatedStorage").Shared.Remotes)
local Path = require("./path")

export type Item = { id: string, qty: number }
type Internal<T> = { value: T }

local Inventory = {}
Inventory.__index = Inventory

function Inventory.new(owner: Player): Inventory
end

function Inventory:AddItem<T>(item: Item)
end

function Inventory.Shared.Helpers:Clamp(n: number)
end

Inventory.Remove = function(self, id: string)
end

local function validate(item: Item): boolean
end

local onTouched = function(hit)
end

function globalHelper()
end
`
	ex := Extract("src/shared/Inventory.luau", "Luau", []byte(src))
	type want struct {
		kind     string
		exported bool
	}
	expect := map[string]want{
		"Item":         {"type", true},
		"Internal":     {"type", false},
		"Inventory":    {"class", true},
		"new":          {"method", true},
		"AddItem":      {"method", true},
		"Clamp":        {"method", true},
		"Remove":       {"method", true},
		"validate":     {"func", false},
		"onTouched":    {"func", false},
		"globalHelper": {"func", true},
	}
	got := map[string]Symbol{}
	for _, s := range ex.Symbols {
		got[s.Name] = s
	}
	for name, w := range expect {
		s, ok := got[name]
		if !ok {
			t.Errorf("symbol %q not extracted; got %+v", name, ex.Symbols)
			continue
		}
		if s.Kind != w.kind || s.Exported != w.exported {
			t.Errorf("%s: kind=%s exported=%v, want kind=%s exported=%v", name, s.Kind, s.Exported, w.kind, w.exported)
		}
	}
	if len(ex.Symbols) != len(expect) {
		t.Errorf("unexpected extra symbols: %+v", ex.Symbols)
	}
	imports := strings.Join(ex.Imports, " | ")
	for _, w := range []string{
		"ReplicatedStorage.Packages.Signal",
		"script.Parent.Config",
		`game:GetService("ReplicatedStorage").Shared.Remotes`,
		"./path",
	} {
		if !strings.Contains(imports, w) {
			t.Errorf("import %q missing from %q", w, imports)
		}
	}
	if len(ex.Imports) != 4 {
		t.Errorf("imports: %q", ex.Imports)
	}
}

func TestLuaSharesLuauRules(t *testing.T) {
	ex := Extract("a.lua", "Lua", []byte("local M = {}\nfunction M.run()\nend\nreturn M\n"))
	if len(ex.Symbols) != 1 || ex.Symbols[0].Name != "run" || ex.Symbols[0].Kind != "method" {
		t.Errorf("%+v", ex.Symbols)
	}
}
