" Vim fallback syntax file for Ichor (.ichor)
if exists("b:current_syntax")
  finish
endif

syn keyword ichorKeyword fn struct import let if else while return break continue as
syn keyword ichorModifier mut
syn keyword ichorType i64 i32 u64 f64 bool Box
syn keyword ichorBoolean true false

syn match ichorNumber "\<\(0[xX][0-9a-fA-F_]\+\|[0-9][0-9_]*\(\.[0-9][0-9_]*\)\?\)\>"
syn match ichorFuncDef "\<fn\s\+\zs[a-zA-Z_][a-zA-Z0-9_]*"
syn match ichorStructName "\<[A-Z][a-zA-Z0-9_]*\>"

syn match ichorLineComment "//.*$"
syn region ichorBlockComment start="/\*" end="\*/"

hi def link ichorKeyword Keyword
hi def link ichorModifier StorageClass
hi def link ichorType Type
hi def link ichorBoolean Boolean
hi def link ichorNumber Number
hi def link ichorFuncDef Function
hi def link ichorStructName Type
hi def link ichorLineComment Comment
hi def link ichorBlockComment Comment

let b:current_syntax = "ichor"
