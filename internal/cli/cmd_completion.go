package cli

import (
	"context"
	"fmt"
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
	switch strings.ToLower(pos[0]) {
	case "bash":
		fmt.Fprint(a.Stdout, bashCompletionScript)
	case "zsh":
		fmt.Fprint(a.Stdout, zshCompletionScript)
	case "fish":
		fmt.Fprint(a.Stdout, fishCompletionScript)
	case "powershell", "pwsh", "ps":
		fmt.Fprint(a.Stdout, powershellCompletionScript)
	default:
		return usagef("unsupported shell %q (supported: bash, zsh, fish, powershell)", pos[0])
	}
	return nil
}

const bashCompletionScript = `# ROrchestrator bash completion for RO and rorch
# Add to ~/.bashrc: eval "$(RO completion bash)"
_rorch_complete() {
    local cur prev cword
    cur="${COMP_WORDS[COMP_CWORD]}"
    prev="${COMP_WORDS[COMP_CWORD-1]}"
    cword=$COMP_CWORD

    local cmds="interactive init doctor auth providers run compete plan review checkpoint rules stats cache context config session memory update completion version help"
    if [[ $cword -eq 1 ]]; then
        COMPREPLY=( $(compgen -W "$cmds --help --version --json --no-color --quiet --verbose --project" -- "$cur") )
        return 0
    fi

    case "${COMP_WORDS[1]}" in
        auth)       COMPREPLY=( $(compgen -W "status" -- "$cur") ) ;;
        cache)      COMPREPLY=( $(compgen -W "stats inspect prune clear" -- "$cur") ) ;;
        checkpoint) COMPREPLY=( $(compgen -W "create list restore" -- "$cur") ) ;;
        compete)    COMPREPLY=( $(compgen -W "--apply --no-verify --json" -- "$cur") ) ;;
        plan)       COMPREPLY=( $(compgen -W "--agent --critique --json" -- "$cur") ) ;;
        context)    COMPREPLY=( $(compgen -W "inspect explain" -- "$cur") ) ;;
        config)     COMPREPLY=( $(compgen -W "show path get set trust" -- "$cur") ) ;;
        session)    COMPREPLY=( $(compgen -W "list show resume" -- "$cur") ) ;;
        memory)     COMPREPLY=( $(compgen -W "list add remove" -- "$cur") ) ;;
        completion) COMPREPLY=( $(compgen -W "bash zsh fish powershell" -- "$cur") ) ;;
        stats)      COMPREPLY=( $(compgen -W "--cache --savings --since --json" -- "$cur") ) ;;
        review)     COMPREPLY=( $(compgen -W "--mode --agent --base --json" -- "$cur") ) ;;
        update)     COMPREPLY=( $(compgen -W "--check --version --json" -- "$cur") ) ;;
        run)        COMPREPLY=( $(compgen -W "--agent --mode --permission --dry-run --show-prompt --no-verify --no-review --continue --session --new-session --isolate --yes --json" -- "$cur") ) ;;
    esac
}
complete -F _rorch_complete RO rorch
`

const zshCompletionScript = `#compdef RO rorch
# ROrchestrator zsh completion for RO and rorch
# Add to ~/.zshrc: eval "$(RO completion zsh)"

_rorch() {
  local -a commands
  commands=(
    'interactive:Launch interactive terminal mode'
    'init:Initialize ROrchestrator in the current project'
    'doctor:Check dependencies, provider CLIs, versions and configuration'
    'auth:Show native provider authentication status'
    'providers:List AI providers and detected capabilities'
    'run:Run a task with automatic routing'
    'review:Review current project changes (read-only)'
    'stats:Show token usage and Cache Intelligence statistics'
    'cache:Inspect, prune or clear the local artifact cache'
    'context:Inspect indexed context or explain file selection'
    'config:Show or change configuration'
    'session:List, show or resume sessions'
    'memory:Manage project memory (decisions, notes)'
    'update:Check for or install ROrchestrator updates'
    'completion:Generate shell completion scripts'
    'version:Show version information'
    'help:Show help for a command'
  )

  if (( CURRENT == 2 )); then
    _describe 'command' commands
    return
  fi

  case "$words[2]" in
    auth)       _values 'subcommand' status ;;
    cache)      _values 'subcommand' stats inspect prune clear ;;
    context)    _values 'subcommand' inspect explain ;;
    config)     _values 'subcommand' show path get set trust ;;
    session)    _values 'subcommand' list show resume ;;
    memory)     _values 'subcommand' list add remove ;;
    completion) _values 'shell' bash zsh fish powershell ;;
    stats)      _arguments '--cache[Show cache intelligence]' '--savings[Show usage breakdown]' '--since[Time window]:duration:' '--json[JSON output]' ;;
    review)     _arguments '--mode[Review mode]:mode:(auto cross-agent)' '--agent[Provider]:agent:(claude antigravity)' '--base[Git diff base]:ref:' '--json[JSON output]' ;;
    update)     _arguments '--check[Check without installing]' '--version[Target version tag]:tag:' '--json[JSON output]' ;;
    run)        _arguments '--agent[Provider]:agent:(claude antigravity)' '--mode[Routing mode]:mode:(auto claude antigravity manual cross-review)' '--permission[Policy]:policy:(read-only edit full)' '--dry-run[Show plan only]' '--show-prompt[Print prompt]' '--no-verify[Skip verification]' '--no-review[Skip review]' '--continue[Resume latest session]' '--session[Resume session ID]:id:' '--new-session[Force fresh session]' '--isolate[Run in git worktree]' '--yes[Confirm prompts]' '--json[JSON output]' ;;
  esac
}

compdef _rorch RO rorch
`

const fishCompletionScript = `# ROrchestrator fish completion for RO and rorch
# Add to ~/.config/fish/completions/RO.fish: RO completion fish > ~/.config/fish/completions/RO.fish

set -l _rorch_cmds interactive init doctor auth providers run review stats cache context config session memory update completion version help

for bin in RO rorch
    complete -c $bin -n "not __fish_seen_subcommand_from $_rorch_cmds" -a interactive -d "Launch interactive terminal mode"
    complete -c $bin -n "not __fish_seen_subcommand_from $_rorch_cmds" -a init -d "Initialize ROrchestrator in current project"
    complete -c $bin -n "not __fish_seen_subcommand_from $_rorch_cmds" -a doctor -d "Check dependencies, providers and auth"
    complete -c $bin -n "not __fish_seen_subcommand_from $_rorch_cmds" -a auth -d "Show native provider authentication status"
    complete -c $bin -n "not __fish_seen_subcommand_from $_rorch_cmds" -a providers -d "List AI providers and capabilities"
    complete -c $bin -n "not __fish_seen_subcommand_from $_rorch_cmds" -a run -d "Run a coding task"
    complete -c $bin -n "not __fish_seen_subcommand_from $_rorch_cmds" -a review -d "Read-only code review"
    complete -c $bin -n "not __fish_seen_subcommand_from $_rorch_cmds" -a stats -d "Usage and Cache Intelligence statistics"
    complete -c $bin -n "not __fish_seen_subcommand_from $_rorch_cmds" -a cache -d "Manage local artifact cache"
    complete -c $bin -n "not __fish_seen_subcommand_from $_rorch_cmds" -a context -d "Inspect context index or explain retrieval"
    complete -c $bin -n "not __fish_seen_subcommand_from $_rorch_cmds" -a config -d "Show or edit configuration"
    complete -c $bin -n "not __fish_seen_subcommand_from $_rorch_cmds" -a session -d "Manage conversation sessions"
    complete -c $bin -n "not __fish_seen_subcommand_from $_rorch_cmds" -a memory -d "Manage project memory"
    complete -c $bin -n "not __fish_seen_subcommand_from $_rorch_cmds" -a update -d "Check for or install updates"
    complete -c $bin -n "not __fish_seen_subcommand_from $_rorch_cmds" -a completion -d "Generate shell completion script"
    complete -c $bin -n "not __fish_seen_subcommand_from $_rorch_cmds" -a version -d "Show version information"

    complete -c $bin -n "__fish_seen_subcommand_from auth" -a "status"
    complete -c $bin -n "__fish_seen_subcommand_from cache" -a "stats inspect prune clear"
    complete -c $bin -n "__fish_seen_subcommand_from context" -a "inspect explain"
    complete -c $bin -n "__fish_seen_subcommand_from config" -a "show path get set trust"
    complete -c $bin -n "__fish_seen_subcommand_from session" -a "list show resume"
    complete -c $bin -n "__fish_seen_subcommand_from memory" -a "list add remove"
    complete -c $bin -n "__fish_seen_subcommand_from completion" -a "bash zsh fish powershell"
    complete -c $bin -n "__fish_seen_subcommand_from stats" -l cache -l savings -l since -l json
    complete -c $bin -n "__fish_seen_subcommand_from update" -l check -l version -l json
end
`

const powershellCompletionScript = `# ROrchestrator PowerShell completion for RO and rorch
# Add to $PROFILE: RO completion powershell | Out-String | Invoke-Expression

$scriptBlock = {
    param($wordToComplete, $commandAst, $cursorPosition)
    $tokens = $commandAst.CommandElements
    $cmds = @(
        'interactive', 'init', 'doctor', 'auth', 'providers', 'run', 'review',
        'stats', 'cache', 'context', 'config', 'session', 'memory',
        'update', 'completion', 'version', 'help'
    )
    if ($tokens.Count -le 2 -and ($tokens.Count -eq 1 -or $wordToComplete -ne '')) {
        $cmds | Where-Object { $_ -like "$wordToComplete*" } | ForEach-Object {
            [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_)
        }
        return
    }
    $sub = $tokens[1].Extent.Text
    $subs = switch ($sub) {
        'auth'       { @('status') }
        'cache'      { @('stats', 'inspect', 'prune', 'clear') }
        'context'    { @('inspect', 'explain') }
        'config'     { @('show', 'path', 'get', 'set', 'trust') }
        'session'    { @('list', 'show', 'resume') }
        'memory'     { @('list', 'add', 'remove') }
        'completion' { @('bash', 'zsh', 'fish', 'powershell') }
        'stats'      { @('--cache', '--savings', '--since', '--json') }
        'review'     { @('--mode', '--agent', '--base', '--json') }
        'update'     { @('--check', '--version', '--json') }
        'run'        { @('--agent', '--mode', '--permission', '--dry-run', '--show-prompt', '--no-verify', '--no-review', '--continue', '--session', '--new-session', '--isolate', '--yes', '--json') }
        default      { @() }
    }
    $subs | Where-Object { $_ -like "$wordToComplete*" } | ForEach-Object {
        [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_)
    }
}
Register-ArgumentCompleter -Native -CommandName RO, rorch -ScriptBlock $scriptBlock
`
