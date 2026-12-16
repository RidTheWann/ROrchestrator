package cli

import (
	"context"
	"fmt"
	"sort"
	"strings"
)

func (a *App) cmdCompletion(_ context.Context, args []string) error {
	fs := a.newFlags("completion", "completion <bash|zsh|fish|powershell>")
	pos, err := parse(fs, args)
	if err != nil {
		return err
	}
	if len(pos) != 1 {
		return usagef("usage: %s completion <bash|zsh|fish|powershell>", a.binaryName())
	}
	script, ok := completionScript(pos[0])
	if !ok {
		return usagef("unsupported shell %q (supported: bash, zsh, fish, powershell)", pos[0])
	}
	fmt.Fprint(a.Stdout, script)
	return nil
}

// completionScript returns the completion script for shell. Every script is
// generated from commands() and commandSpecs, so the shells cannot drift
// apart or fall behind the commands.
func completionScript(shell string) (string, bool) {
	m := buildCompletionModel()
	switch strings.ToLower(shell) {
	case "bash":
		return m.bash(), true
	case "zsh":
		return m.zsh(), true
	case "fish":
		return m.fish(), true
	case "powershell", "pwsh", "ps":
		return m.powershell(), true
	}
	return "", false
}

// complCmd is one top-level command as the completion scripts see it.
type complCmd struct {
	name    string
	summary string
	spec    cmdSpec
}

type completionModel struct {
	cmds []complCmd
}

func buildCompletionModel() completionModel {
	var m completionModel
	for _, c := range commands() {
		m.cmds = append(m.cmds, complCmd{name: c.name, summary: c.summary, spec: commandSpecs[c.name]})
	}
	m.cmds = append(m.cmds, complCmd{name: "help", summary: "Show help for a command"})
	return m
}

// topWords are the words offered before a command: commands and global flags.
func (m completionModel) topWords() []string {
	var w []string
	for _, c := range m.cmds {
		w = append(w, c.name)
	}
	return append(w, flagWords(globalFlagSpecs)...)
}

// withJSON adds the global --json flag (honoured by every command) to flags.
func withJSON(flags []flagSpec) []flagSpec {
	if _, ok := lookupFlag(flags, "json"); ok {
		return flags
	}
	return append(append([]flagSpec{}, flags...), jsonFlagSpec)
}

// flagWords renders flags as --name (single-letter flags as -x).
func flagWords(flags []flagSpec) []string {
	var w []string
	for _, f := range flags {
		w = append(w, flagToken(f.name))
	}
	return w
}

func flagToken(name string) string {
	if len(name) == 1 {
		return "-" + name
	}
	return "--" + name
}

// globalValueFlagTokens are the global flags whose next word is a value.
func globalValueFlagTokens() []string {
	var w []string
	for _, f := range globalFlagSpecs {
		if f.value {
			w = append(w, flagToken(f.name))
		}
	}
	return w
}

// complContext is one place where flags and positionals are completed:
// a command without subcommands, or one subcommand.
type complContext struct {
	key   string   // "run" or "accounts add"
	names []string // subcommand name and aliases (empty for a command)
	first []string // values of the first positional in this context
	flags []flagSpec
}

func (c complCmd) contexts() []complContext {
	if len(c.spec.subs) == 0 {
		return []complContext{{key: c.name, first: c.spec.args, flags: withJSON(c.spec.flags)}}
	}
	var out []complContext
	for _, s := range c.spec.subs {
		out = append(out, complContext{key: c.name + " " + s.name, names: append([]string{s.name}, s.aliases...), first: s.args, flags: withJSON(s.flags)})
	}
	return out
}

func (c complCmd) subNames() []string {
	var w []string
	for _, s := range c.spec.subs {
		w = append(w, s.name)
	}
	return w
}

// valueFlags returns the flags of flags that take a value.
func valueFlags(flags []flagSpec) []flagSpec {
	var out []flagSpec
	for _, f := range flags {
		if f.value {
			out = append(out, f)
		}
	}
	return out
}

// ---- bash -----------------------------------------------------------------

func bashPrevCase(b *strings.Builder, indent string, flags []flagSpec) {
	vf := valueFlags(flags)
	if len(vf) == 0 {
		return
	}
	fmt.Fprintf(b, "%scase \"$prev\" in\n", indent)
	for _, f := range vf {
		pat := "-" + f.name + "|--" + f.name
		if len(f.values) > 0 {
			fmt.Fprintf(b, "%s    %s) COMPREPLY=( $(compgen -W %q -- \"$cur\") ); return 0 ;;\n", indent, pat, strings.Join(f.values, " "))
		} else {
			fmt.Fprintf(b, "%s    %s) COMPREPLY=(); return 0 ;;\n", indent, pat)
		}
	}
	fmt.Fprintf(b, "%sesac\n", indent)
}

func (m completionModel) bash() string {
	var b strings.Builder
	b.WriteString(`# ROrchestrator bash completion for RO and rorch (generated from the command registry)
# Add to ~/.bashrc: eval "$(RO completion bash)"
_rorch_complete() {
    local cur="${COMP_WORDS[COMP_CWORD]}" prev="${COMP_WORDS[COMP_CWORD-1]}"
    local i=1 w cmd="" cmdi=0 sub=""
    while (( i < COMP_CWORD )); do
        w="${COMP_WORDS[i]}"
        case "$w" in
`)
	fmt.Fprintf(&b, "            %s) (( i += 2 )); continue ;;\n", strings.Join(globalValueFlagTokens(), "|"))
	b.WriteString(`            -*) (( i += 1 )); continue ;;
        esac
        cmd="$w"; cmdi=$i; break
    done
    if [[ -z "$cmd" ]]; then
`)
	bashPrevCase(&b, "        ", globalFlagSpecs)
	fmt.Fprintf(&b, "        COMPREPLY=( $(compgen -W %q -- \"$cur\") )\n        return 0\n    fi\n", strings.Join(m.topWords(), " "))
	b.WriteString(`    local n=$(( COMP_CWORD - cmdi ))
    (( n > 1 )) && sub="${COMP_WORDS[cmdi+1]}"
    local words=""
    case "$cmd" in
`)
	for _, c := range m.cmds {
		ctxs := c.contexts()
		fmt.Fprintf(&b, "        %s)\n", c.name)
		if len(c.spec.subs) == 0 {
			ctx := ctxs[0]
			bashPrevCase(&b, "            ", ctx.flags)
			if len(ctx.first) > 0 {
				fmt.Fprintf(&b, "            if (( n == 1 )); then words=%q; else words=%q; fi ;;\n", strings.Join(append(append([]string{}, ctx.first...), flagWords(ctx.flags)...), " "), strings.Join(flagWords(ctx.flags), " "))
			} else {
				fmt.Fprintf(&b, "            words=%q ;;\n", strings.Join(flagWords(ctx.flags), " "))
			}
			continue
		}
		fmt.Fprintf(&b, "            if (( n == 1 )); then words=%q; else\n", strings.Join(c.subNames(), " "))
		b.WriteString("            case \"$sub\" in\n")
		for _, ctx := range ctxs {
			fmt.Fprintf(&b, "                %s)\n", strings.Join(ctx.names, "|"))
			bashPrevCase(&b, "                    ", ctx.flags)
			if len(ctx.first) > 0 {
				fmt.Fprintf(&b, "                    if (( n == 2 )); then words=%q; else words=%q; fi ;;\n", strings.Join(append(append([]string{}, ctx.first...), flagWords(ctx.flags)...), " "), strings.Join(flagWords(ctx.flags), " "))
			} else {
				fmt.Fprintf(&b, "                    words=%q ;;\n", strings.Join(flagWords(ctx.flags), " "))
			}
		}
		b.WriteString("            esac; fi ;;\n")
	}
	b.WriteString(`    esac
    COMPREPLY=( $(compgen -W "$words" -- "$cur") )
    return 0
}
complete -F _rorch_complete RO rorch
`)
	return b.String()
}

// ---- zsh ------------------------------------------------------------------

func zshQuote(s string) string { return "'" + strings.ReplaceAll(s, "'", `'\''`) + "'" }

func zshPrevCase(b *strings.Builder, indent string, flags []flagSpec) {
	vf := valueFlags(flags)
	if len(vf) == 0 {
		return
	}
	fmt.Fprintf(b, "%scase \"$prev\" in\n", indent)
	for _, f := range vf {
		pat := "-" + f.name + "|--" + f.name
		if len(f.values) > 0 {
			fmt.Fprintf(b, "%s  %s) compadd -- %s; return ;;\n", indent, pat, strings.Join(f.values, " "))
		} else {
			fmt.Fprintf(b, "%s  %s) _default; return ;;\n", indent, pat)
		}
	}
	fmt.Fprintf(b, "%sesac\n", indent)
}

func (m completionModel) zsh() string {
	var b strings.Builder
	b.WriteString(`#compdef RO rorch
# ROrchestrator zsh completion for RO and rorch (generated from the command registry)
# Add to ~/.zshrc: eval "$(RO completion zsh)"

_rorch() {
  local cur="${words[CURRENT]}" prev="${words[CURRENT-1]}"
  local i=2 w cmd="" cmdi=0 sub=""
  local -a commands
  commands=(
`)
	for _, c := range m.cmds {
		fmt.Fprintf(&b, "    %s\n", zshQuote(c.name+":"+c.summary))
	}
	b.WriteString("  )\n  while (( i < CURRENT )); do\n    w=\"${words[i]}\"\n    case \"$w\" in\n")
	fmt.Fprintf(&b, "      %s) (( i += 2 )); continue ;;\n", strings.Join(globalValueFlagTokens(), "|"))
	b.WriteString(`      -*) (( i += 1 )); continue ;;
    esac
    cmd="$w"; cmdi=$i; break
  done
  if [[ -z "$cmd" ]]; then
`)
	zshPrevCase(&b, "    ", globalFlagSpecs)
	fmt.Fprintf(&b, "    if [[ \"$cur\" == -* ]]; then compadd -- %s; else _describe 'command' commands; fi\n    return\n  fi\n", strings.Join(flagWords(globalFlagSpecs), " "))
	b.WriteString(`  local n=$(( CURRENT - cmdi ))
  (( n > 1 )) && sub="${words[cmdi+1]}"
  case "$cmd" in
`)
	for _, c := range m.cmds {
		ctxs := c.contexts()
		fmt.Fprintf(&b, "    %s)\n", c.name)
		if len(c.spec.subs) == 0 {
			ctx := ctxs[0]
			zshPrevCase(&b, "      ", ctx.flags)
			if len(ctx.first) > 0 {
				fmt.Fprintf(&b, "      if (( n == 1 )); then compadd -- %s; fi\n", strings.Join(ctx.first, " "))
			}
			if fw := flagWords(ctx.flags); len(fw) > 0 {
				fmt.Fprintf(&b, "      compadd -- %s ;;\n", strings.Join(fw, " "))
			} else {
				b.WriteString("      ;;\n")
			}
			continue
		}
		fmt.Fprintf(&b, "      if (( n == 1 )); then compadd -- %s; return; fi\n", strings.Join(c.subNames(), " "))
		b.WriteString("      case \"$sub\" in\n")
		for _, ctx := range ctxs {
			fmt.Fprintf(&b, "        %s)\n", strings.Join(ctx.names, "|"))
			zshPrevCase(&b, "          ", ctx.flags)
			if len(ctx.first) > 0 {
				fmt.Fprintf(&b, "          if (( n == 2 )); then compadd -- %s; fi\n", strings.Join(ctx.first, " "))
			}
			fmt.Fprintf(&b, "          compadd -- %s ;;\n", strings.Join(flagWords(ctx.flags), " "))
		}
		b.WriteString("      esac ;;\n")
	}
	b.WriteString(`  esac
}

compdef _rorch RO rorch
`)
	return b.String()
}

// ---- fish -----------------------------------------------------------------

func fishQuote(s string) string {
	return "'" + strings.ReplaceAll(strings.ReplaceAll(s, `\`, `\\`), "'", `\'`) + "'"
}

func fishFlag(b *strings.Builder, cond string, f flagSpec) {
	opt := "-l " + f.name
	if len(f.name) == 1 {
		opt = "-s " + f.name
	}
	fmt.Fprintf(b, "    complete -c $bin -n %s %s", fishQuote(cond), opt)
	if f.value {
		b.WriteString(" -r")
		if len(f.values) > 0 {
			fmt.Fprintf(b, " -x -a %s", fishQuote(strings.Join(f.values, " ")))
		}
	}
	if f.help != "" {
		fmt.Fprintf(b, " -d %s", fishQuote(f.help))
	}
	b.WriteString("\n")
}

func (m completionModel) fish() string {
	var b strings.Builder
	b.WriteString(`# ROrchestrator fish completion for RO and rorch (generated from the command registry)
# Save with: RO completion fish > ~/.config/fish/completions/RO.fish

# __rorch_args prints the positional words typed so far (command, subcommand,
# arguments), skipping flags and the values of global value flags.
function __rorch_args
    set -l toks (commandline -opc)
    set -e toks[1]
    set -l skip 0
    for t in $toks
        if test $skip -eq 1
            set skip 0
            continue
        end
        switch $t
`)
	fmt.Fprintf(&b, "            case %s\n                set skip 1\n", strings.Join(globalValueFlagTokens(), " "))
	b.WriteString(`            case '-*'
            case '*'
                echo $t
        end
    end
end

# __rorch_at N|any CMD [SUB...]: N positional words typed (or any number),
# the first is CMD and, when SUBs are given, the second is one of them.
function __rorch_at
    set -l a (__rorch_args)
    if test "$argv[1]" != any; and test (count $a) -ne $argv[1]
        return 1
    end
    test (count $a) -ge 1; or return 1
    test "$a[1]" = "$argv[2]"; or return 1
    if test (count $argv) -ge 3
        test (count $a) -ge 2; or return 1
        contains -- $a[2] $argv[3..-1]; or return 1
    end
    return 0
end

function __rorch_none
    test (count (__rorch_args)) -eq 0
end

for bin in RO rorch
`)
	for _, c := range m.cmds {
		fmt.Fprintf(&b, "    complete -c $bin -f -n __rorch_none -a %s -d %s\n", c.name, fishQuote(c.summary))
	}
	for _, f := range globalFlagSpecs {
		fishFlag(&b, "__rorch_none", f)
	}
	for _, c := range m.cmds {
		if len(c.spec.subs) == 0 {
			ctx := c.contexts()[0]
			if len(ctx.first) > 0 {
				fmt.Fprintf(&b, "    complete -c $bin -f -n %s -a %s\n", fishQuote("__rorch_at 1 "+c.name), fishQuote(strings.Join(ctx.first, " ")))
			}
			for _, f := range ctx.flags {
				fishFlag(&b, "__rorch_at any "+c.name, f)
			}
			continue
		}
		fmt.Fprintf(&b, "    complete -c $bin -f -n %s -a %s\n", fishQuote("__rorch_at 1 "+c.name), fishQuote(strings.Join(c.subNames(), " ")))
		for _, ctx := range c.contexts() {
			subs := strings.Join(ctx.names, " ")
			if len(ctx.first) > 0 {
				fmt.Fprintf(&b, "    complete -c $bin -f -n %s -a %s\n", fishQuote("__rorch_at 2 "+c.name+" "+subs), fishQuote(strings.Join(ctx.first, " ")))
			}
			for _, f := range ctx.flags {
				fishFlag(&b, "__rorch_at any "+c.name+" "+subs, f)
			}
		}
	}
	b.WriteString("end\n")
	return b.String()
}

// ---- PowerShell -----------------------------------------------------------

func psQuote(s string) string { return "'" + strings.ReplaceAll(s, "'", "''") + "'" }

func psArray(words []string) string {
	q := make([]string, len(words))
	for i, w := range words {
		q[i] = psQuote(w)
	}
	return "@(" + strings.Join(q, ", ") + ")"
}

func (m completionModel) powershell() string {
	var b strings.Builder
	b.WriteString(`# ROrchestrator PowerShell completion for RO and rorch (generated from the command registry)
# Add to $PROFILE: RO completion powershell | Out-String | Invoke-Expression

$scriptBlock = {
    param($wordToComplete, $commandAst, $cursorPosition)
`)
	fmt.Fprintf(&b, "    $globalValueFlags = %s\n", psArray(globalValueFlagTokens()))
	fmt.Fprintf(&b, "    $top = %s\n", psArray(m.topWords()))
	// $subs: command -> subcommands; $alias: "cmd alias" -> "cmd sub";
	// $first: context -> values of its first positional; $flags: context ->
	// flags; $values: "context|--flag" -> values of a value flag.
	subs := map[string][]string{}
	alias := map[string]string{}
	first := map[string][]string{}
	flags := map[string][]string{}
	values := map[string][]string{}
	for _, c := range m.cmds {
		if len(c.spec.subs) > 0 {
			subs[c.name] = c.subNames()
		}
		for _, ctx := range c.contexts() {
			for _, n := range ctx.names {
				alias[c.name+" "+n] = ctx.key
			}
			if len(ctx.first) > 0 {
				first[ctx.key] = ctx.first
			}
			flags[ctx.key] = flagWords(ctx.flags)
			for _, f := range valueFlags(ctx.flags) {
				values[ctx.key+"|"+flagToken(f.name)] = f.values
			}
		}
	}
	for _, f := range valueFlags(globalFlagSpecs) {
		values["|"+flagToken(f.name)] = f.values
	}
	writeTable := func(name string, tbl map[string][]string) {
		fmt.Fprintf(&b, "    $%s = @{\n", name)
		keys := make([]string, 0, len(tbl))
		for k := range tbl {
			keys = append(keys, k)
		}
		sort.Strings(keys)
		for _, k := range keys {
			fmt.Fprintf(&b, "        %s = %s\n", psQuote(k), psArray(tbl[k]))
		}
		b.WriteString("    }\n")
	}
	writeTable("subs", subs)
	writeTable("first", first)
	writeTable("flags", flags)
	writeTable("values", values)
	b.WriteString("    $alias = @{\n")
	akeys := make([]string, 0, len(alias))
	for k := range alias {
		akeys = append(akeys, k)
	}
	sort.Strings(akeys)
	for _, k := range akeys {
		fmt.Fprintf(&b, "        %s = %s\n", psQuote(k), psQuote(alias[k]))
	}
	b.WriteString(`    }
    $words = @($commandAst.CommandElements | Select-Object -Skip 1 | ForEach-Object { $_.Extent.Text })
    if ($wordToComplete -ne '' -and $words.Count -gt 0) { $words = @($words | Select-Object -SkipLast 1) }
    $pos = @(); $skip = $false
    foreach ($t in $words) {
        if ($skip) { $skip = $false; continue }
        if ($pos.Count -eq 0 -and $globalValueFlags -contains $t) { $skip = $true; continue }
        if (-not $t.StartsWith('-')) { $pos += $t }
    }
    $prev = if ($words.Count -gt 0) { $words[-1] } else { '' }
    $candidates = @()
    if ($pos.Count -eq 0) {
        if ($values.ContainsKey("|$prev")) { $candidates = $values["|$prev"] } else { $candidates = $top }
    } else {
        $cmd = $pos[0]
        $ctx = $cmd
        $n = $pos.Count
        if ($subs.ContainsKey($cmd)) {
            if ($n -eq 1) { $candidates = $subs[$cmd]; $ctx = $null }
            elseif ($alias.ContainsKey("$cmd $($pos[1])")) { $ctx = $alias["$cmd $($pos[1])"]; $n = $n - 1 }
            else { $ctx = $null }
        }
        if ($ctx) {
            if ($values.ContainsKey("$ctx|$prev")) { $candidates = $values["$ctx|$prev"] }
            else {
                if ($n -eq 1 -and $first.ContainsKey($ctx)) { $candidates += $first[$ctx] }
                if ($flags.ContainsKey($ctx)) { $candidates += $flags[$ctx] }
            }
        }
    }
    $candidates | Where-Object { $_ -like "$wordToComplete*" } | ForEach-Object {
        [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_)
    }
}
Register-ArgumentCompleter -Native -CommandName RO, rorch -ScriptBlock $scriptBlock
`)
	return b.String()
}
