" Filetype detection for Cremona sources.
" Install: copy to ~/.vim/ftdetect/cremona.vim
"          (Neovim: ~/.config/nvim/ftdetect/cremona.vim)
" ftdetect scripts are sourced automatically; no augroup is needed here.
au BufRead,BufNewFile *.cremona,*.vv,*.vvt setfiletype cremona

" Optional: shebang-only scripts without a recognised extension.
" Drop this in ~/.vim/scripts.vim (or ~/.config/nvim/scripts.vim) instead:
"   if getline(1) =~ '^#!.*\<cremona\>'
"     setfiletype cremona
"   endif
