# The prompt: Starship with xctx's look (starship.toml in this folder). Starship is not bundled; without it, a
# plain prompt is used. Install it with `brew bundle --file=shell/Brewfile`.
if (( $+commands[starship] )); then
  export STARSHIP_CONFIG="${0:A:h}/starship.toml"
  # Starship logs under ~/.cache; keep that in xctx's folder.
  export STARSHIP_CACHE="${ZDOTDIR:-$HOME}/cache/starship"
  eval "$(starship init zsh)"
else
  PROMPT='%F{cyan}%~%f %F{green}❯%f '
fi
