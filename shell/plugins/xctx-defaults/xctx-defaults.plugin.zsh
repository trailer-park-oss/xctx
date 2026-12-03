# xctx's own defaults: `ls` is lsd when it is installed (else a coloured `ls`), and tab completion with a
# selectable menu that ignores case.
export CLICOLOR=1
export LSCOLORS=ExGxFxdaCxDaDahbadacec
(( $+commands[lsd] )) && alias ls=lsd

autoload -Uz compinit && compinit -u -d "${ZDOTDIR:-$HOME}/.zcompdump"
zstyle ':completion:*' menu select
zstyle ':completion:*' matcher-list 'm:{a-z}={A-Z}'
