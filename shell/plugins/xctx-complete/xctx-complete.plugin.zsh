# Tab shows folders and files in xctx's own popup. When several match, this sends the list to the terminal in a
# private escape sequence (ESC ] 7770 ; word RS items BEL, see xctx-term's completion.rs) and the app draws it; the
# app then replaces the word with the item you pick. Press Tab again after a folder to see what is inside it, at any
# depth. It is for `cd` (folders only), for commands that take paths, and for any word that starts like a path
# (`/`, `./`, `../`, `~/`). One match, no match, a command name, variables, and every other command (git branches,
# ssh hosts, ...) are left to zsh's own completion. Only active inside xctx, which sets XCTX_NATIVE_COMPLETION.
[[ -n $XCTX_NATIVE_COMPLETION ]] || return 0

# Commands whose arguments are files or folders.
typeset -ga _xctx_path_commands
_xctx_path_commands=(
  ls ll la lsd eza tree cat bat less more head tail vim vi nvim nano code cursor subl open
  cp mv rm rmdir mkdir touch ln source . chmod chown du file stat wc diff tar zip unzip
)

xctx-complete() {
  emulate -L zsh
  setopt extendedglob

  # The word under the cursor as typed (it may contain backslashes or quotes), and the command it belongs to.
  local -a words
  words=( ${(z)LBUFFER} )
  local word=${words[-1]}
  [[ $LBUFFER == *[[:space:]] && $LBUFFER != *\\[[:space:]] ]] && word=
  local i
  for (( i = $#words; i >= 1; i-- )); do
    [[ ${words[i]} == (';'|'&&'|'||'|'|'|'&') ]] && break
  done
  local cmd=${words[i+1]}
  if [[ -z $cmd || ( -n $word && $cmd == $word ) || $word == *[\$\`\(\)\;\&\|\<\>\*\?\[]* ]]; then
    zle expand-or-complete
    return
  fi

  local foldersonly=0
  if [[ $cmd == (cd|pushd|z|zi) ]]; then
    foldersonly=1
  elif (( ! ${_xctx_path_commands[(Ie)$cmd]} )) && [[ $word != (/|./|../|\~/)* ]]; then
    zle expand-or-complete
    return
  fi

  # Look the folder up as the shell would read it, but insert text quoted for the shell.
  local real=${(Q)word}
  local dirpart=${real%"${real##*/}"}
  local prefix=${real##*/}
  local dir=${dirpart/#\~/$HOME}
  [[ -z $dir ]] && dir=./
  # (q) turns an empty string into '', so the folder part is quoted only when there is one.
  local shown=
  if [[ $dirpart == \~* ]]; then
    shown="~${${dirpart#\~}:+${(q)${dirpart#\~}}}"
  elif [[ -n $dirpart ]]; then
    shown=${(q)dirpart}
  fi

  local -a hits
  if (( foldersonly )); then
    hits=( ${dir}(#i)${prefix}*(N-/) )
  else
    hits=( ${dir}(#i)${prefix}*(N) )
  fi
  if (( $#hits < 2 )); then
    zle expand-or-complete
    return
  fi

  local hit name payload=$word count=0
  for hit in $hits; do
    (( ++count > 200 )) && break
    name=${hit:t}
    [[ $name == *[$'\a\e\x1e\x1f']* ]] && continue
    if [[ -d $hit ]]; then
      payload+=$'\x1e'd$'\x1f'${name}/$'\x1f'${shown}${(q)name}/
    else
      payload+=$'\x1e'f$'\x1f'${name}$'\x1f'${shown}${(q)name}
    fi
  done
  print -rn -- $'\e]7770;'${payload}$'\a'
}
zle -N xctx-complete
bindkey '^I' xctx-complete
