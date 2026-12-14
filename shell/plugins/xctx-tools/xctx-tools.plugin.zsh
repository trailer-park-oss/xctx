# xctx's command-line tool setup. Each line only does something when its program is available, so a Mac without
# a tool is unaffected. fzf, starship, zoxide, lsd, bat, delta and lazygit come with the app (`shell/tools.txt`), and
# so does harness, the xctx-harness coding agent (`mise-tasks/harness`);
# `shell/Brewfile` lists the optional rest, installed with `brew bundle --file=Brewfile`.

# mise: puts the node, rust and other versions a project pins on the PATH, which the prompt then shows.
(( $+commands[mise] )) && eval "$(mise activate zsh)"

# fzf: Ctrl-T (files), Ctrl-R (history), Alt-C (directories). Files come from fd when it is installed.
if (( $+commands[fzf] )); then
  () {
    local init
    init=$(fzf --zsh 2>/dev/null) && eval "$init"
  }
  if (( $+commands[fd] )); then
    export FZF_DEFAULT_COMMAND='fd --type f --hidden --follow --exclude .git'
    export FZF_CTRL_T_COMMAND=$FZF_DEFAULT_COMMAND
  fi
fi

# zoxide: `z <part of a path>` jumps to a folder you have used. Its database lives in xctx's folder, not in ~.
if (( $+commands[zoxide] )); then
  export _ZO_DATA_DIR="${ZDOTDIR:-$HOME}/zoxide"
  eval "$(zoxide init zsh)"
fi

(( $+commands[bat] )) && alias cat='bat --paging=never'
(( $+commands[kubecolor] )) && alias kubectl=kubecolor

# delta pages `git diff`, `git log -p` and `git show`. Set through git's environment config, so ~/.gitconfig is
# never touched, and skipped if the environment already sets git config.
if (( $+commands[delta] && ! ${+GIT_CONFIG_COUNT} )); then
  export GIT_CONFIG_COUNT=3
  export GIT_CONFIG_KEY_0=core.pager GIT_CONFIG_VALUE_0=delta
  export GIT_CONFIG_KEY_1=interactive.diffFilter GIT_CONFIG_VALUE_1='delta --color-only'
  export GIT_CONFIG_KEY_2=delta.navigate GIT_CONFIG_VALUE_2=true
fi

(( $+commands[lazygit] )) && alias lg=lazygit
(( $+commands[lazydocker] )) && alias lzd=lazydocker

# harness, the coding agent: Tab completes its commands and options. The completion script is cached in xctx's
# folder and made again whenever the harness program is newer than the cache, so an update brings its new options.
if (( $+commands[harness] && $+functions[compdef] )); then
  () {
    local cache="${ZDOTDIR:-$HOME}/harness-completion.zsh"
    if [[ ! -s $cache || $commands[harness] -nt $cache ]]; then
      harness completions zsh >| "$cache.tmp" 2>/dev/null && mv -f "$cache.tmp" "$cache" || rm -f "$cache.tmp"
    fi
    [[ -s $cache ]] && source "$cache"
  }
fi
