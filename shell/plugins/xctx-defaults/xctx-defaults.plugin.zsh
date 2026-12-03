# xctx's own defaults: `ls` is lsd when it is installed (else a coloured `ls`), and tab completion with a
# selectable menu that ignores case, in both directions (`cd doc` finds Documents, `cd Doc` finds docs).
export CLICOLOR=1
export LSCOLORS=ExGxFxdaCxDaDahbadacec
(( $+commands[lsd] )) && alias ls=lsd

# Grey suggestions come from history, then from completion, so they work before any history exists.
ZSH_AUTOSUGGEST_STRATEGY=(history completion)

autoload -Uz compinit && compinit -u -d "${ZDOTDIR:-$HOME}/.zcompdump"
# The first Tab inserts the first match and each further Tab moves to the next, so Tab always does something visible.
setopt menu_complete
zstyle ':completion:*' menu select
zstyle ':completion:*' matcher-list 'm:{a-zA-Z}={A-Za-z}'
