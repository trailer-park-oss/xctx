# Loads powerlevel10k (v1.21.0, https://github.com/romkatv/powerlevel10k) from this folder, with the "rainbow" look.
# Written for xctx; the other files here are powerlevel10k's own. Its gitstatus backend is GPL-3.0 and is not
# shipped, so git status comes from plain `git` instead. To change the look, swap the config file below for
# another of powerlevel10k's (classic, rainbow, pure, ...) or your own.
#
# powerlevel10k keeps a cache file under $XDG_CACHE_HOME; it is pointed at xctx's folder for this load only,
# so nothing is written to ~/.cache and other programs never see the change.
() {
  local XDG_CACHE_HOME="${ZDOTDIR:-$HOME}/cache"
  command mkdir -p -- "$XDG_CACHE_HOME"
  source "${1}/powerlevel10k.zsh-theme"
  source "${1}/config/p10k-rainbow.zsh"
  typeset -g POWERLEVEL9K_DISABLE_GITSTATUS=true
  typeset -g POWERLEVEL9K_DISABLE_CONFIGURATION_WIZARD=true
  typeset -g POWERLEVEL9K_INSTANT_PROMPT=off
} "${0:A:h}"
