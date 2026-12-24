import Checker

/-!
# `nsl-check`: the Lean checker as a program

Reads one core program per line from standard input and prints, for each,
`accept <effect>` with the worst effect the rules report for it, or
`reject`. `nucle_lang/tests/lean_differential.rs` writes the programs and
compares these verdicts with the Rust checker's.

A line is a list of enums and functions followed by the program's
statement, in prefix form:

    enum <name> <n> <tag> <ty> ...                (repeated)
    fn <name> <n> <param> <ty> ... <ty> <stmt>    (repeated)
    main <stmt>

    <ceiling> ::= none | hw | syn | sqn | key
    <ty>      ::= fn <ceiling> <m> <ty> ... <ty> | pool <profile> | poolv <param>
                | base <name> | res <ty> <ty> | enum <name>
    <value>   ::= pool <profile> | out <base> | lit <base>
                | ok <ty> <ty> <a> | err <ty> <ty> <a>
                | var <enum> <tag> | vara <enum> <tag> <a>
    <stmt>    ::= op <store | sim | get | del1 | del0 | syn1 | syn0 | sqn1 | sqn0>
                | seq <stmt> <stmt> | alt <stmt> <stmt>
                | clo <x> <ceiling> <n> <param> <ty> ... <ty> <stmt> <stmt>
                | alias <x> <ceiling> <y> <stmt>
                | call <x> <g> <n> <arg> ... <m> <ty> ... <ty> <stmt>
                | callf <x> <f> <n> <arg> ... <k> <param> <prof <p> | var <q>> ... <stmt>
                | val <x> <value> <stmt>
                | try <x> <ty> <y> <stmt> | mt <y> <tag> <z> <stmt> <stmt> | nomatch <y>
                | ret <ty> <a> | loop <stmt>

After the parameters of a function or closure comes the type it returns, and
so it does in a `fn <ceiling> <m> <ty> ... <ty>`, a closure's type. In a
call, `x` is the name the result gets in the statement that follows; the types
after the arguments are the ones the called closure's type gives, what it
returns last; and the arguments of a function are followed by the profiles the
checker gave its type parameters. An enum's variant that carries nothing has
the payload `base Void`. `ok` and `err` are followed by the two types of the
`Result` and the name of what goes in it. `ret` gives back what a name holds,
from a body that returns the type. `del0` is a delete without its
confirmation, `syn1`/`sqn1` a synthesis or sequencing with one, and so on.
-/

open NucleScript

def parseCeiling : String → Option (Option Ceiling)
  | "none" => some none
  | "hw" => some (some .hardware)
  | "syn" => some (some .synthesis)
  | "sqn" => some (some .sequencing)
  | "key" => some (some .physicalKey)
  | _ => none

def parseOp : String → Option Op
  | "store" => some .store
  | "sim" => some .simulateStore
  | "get" => some .retrieve
  | "del1" => some (.delete true)
  | "del0" => some (.delete false)
  | "syn1" => some (.synthesise true)
  | "syn0" => some (.synthesise false)
  | "sqn1" => some (.sequence true)
  | "sqn0" => some (.sequence false)
  | _ => none

def takeN : Nat → List String → Option (List String × List String)
  | 0, rest => some ([], rest)
  | n + 1, a :: rest => do
    let (as, r) ← takeN n rest
    pure (a :: as, r)
  | _ + 1, [] => none

/-- The variants of each enum, which a type that names one lists. -/
abbrev Tags := Name → List Name

mutual
partial def parseTy (tags : Tags) : List String → Option (Ty × List String)
  | "fn" :: c :: m :: rest => do
    let k ← parseCeiling c
    let (ts, r₁) ← parseTys tags (← m.toNat?) rest
    let (t, r) ← parseTy tags r₁
    pure (.fn k ts t, r)
  | "pool" :: p :: rest => some (.pool (.prof p), rest)
  | "poolv" :: v :: rest => some (.pool (.var v), rest)
  | "base" :: b :: rest => some (.base b, rest)
  | "res" :: rest => do
    let (t, r₁) ← parseTy tags rest
    let (e, r₂) ← parseTy tags r₁
    pure (Ty.res t e, r₂)
  | "enum" :: e :: rest => some (.enum e (tags e), rest)
  | _ => none

partial def parseTys (tags : Tags) : Nat → List String → Option (List Ty × List String)
  | 0, rest => some ([], rest)
  | n + 1, rest => do
    let (t, r₀) ← parseTy tags rest
    let (ts, r) ← parseTys tags n r₀
    pure (t :: ts, r)
end

/-- Names, each with a type: a list of parameters, or an enum's variants. -/
def parseParams (tags : Tags) : Nat → List String → Option (Params × List String)
  | 0, rest => some ([], rest)
  | n + 1, p :: rest => do
    let (t, r₀) ← parseTy tags rest
    let (ps, r) ← parseParams tags n r₀
    pure ((p, t) :: ps, r)
  | _ + 1, [] => none

def parseInst : Nat → List String → Option (List (Name × PTy) × List String)
  | 0, rest => some ([], rest)
  | n + 1, v :: "prof" :: p :: rest => do
    let (is, r) ← parseInst n rest
    pure ((v, .prof p) :: is, r)
  | n + 1, v :: "var" :: q :: rest => do
    let (is, r) ← parseInst n rest
    pure ((v, .var q) :: is, r)
  | _ + 1, _ => none

def parseValue (tags : Tags) : List String → Option (VExpr × List String)
  | "pool" :: p :: rest => some (.pool p, rest)
  | "out" :: b :: rest => some (.outcome b, rest)
  | "lit" :: b :: rest => some (.lit b, rest)
  | "ok" :: rest => result .ok rest
  | "err" :: rest => result .err rest
  | "var" :: e :: tag :: rest => some (.variant e tag none, rest)
  | "vara" :: e :: tag :: a :: rest => some (.variant e tag (some a), rest)
  | _ => none
where
  result (make : Ty → Ty → Name → VExpr) (rest : List String) : Option (VExpr × List String) := do
    let (t, r₁) ← parseTy tags rest
    let (e, r₂) ← parseTy tags r₁
    match r₂ with
    | a :: r => some (make t e a, r)
    | [] => none

partial def parseStmt (tags : Tags) : List String → Option (Stmt × List String)
  | "op" :: k :: rest => (parseOp k).map fun o => (.op o, rest)
  | "seq" :: rest => do
    let (a, r₁) ← parseStmt tags rest
    let (b, r₂) ← parseStmt tags r₁
    pure (.seq a b, r₂)
  | "alt" :: rest => do
    let (a, r₁) ← parseStmt tags rest
    let (b, r₂) ← parseStmt tags r₁
    pure (.choice a b, r₂)
  | "clo" :: x :: c :: n :: rest => do
    let k ← parseCeiling c
    let (ps, r₀) ← parseParams tags (← n.toNat?) rest
    let (t, r₁) ← parseTy tags r₀
    let (body, r₂) ← parseStmt tags r₁
    let (s, r) ← parseStmt tags r₂
    pure (.letClosure x k ps t body s, r)
  | "alias" :: x :: c :: y :: rest => do
    let k ← parseCeiling c
    let (s, r) ← parseStmt tags rest
    pure (.letAlias x k y s, r)
  | "call" :: x :: g :: n :: rest => do
    let (args, r₀) ← takeN (← n.toNat?) rest
    match r₀ with
    | m :: r₁ =>
      let (ts, r₂) ← parseTys tags (← m.toNat?) r₁
      let (t, r₃) ← parseTy tags r₂
      let (s, r) ← parseStmt tags r₃
      pure (.callClosure x g args ts t s, r)
    | [] => none
  | "callf" :: x :: f :: n :: rest => do
    let (args, r₀) ← takeN (← n.toNat?) rest
    match r₀ with
    | k :: r₁ =>
      let (inst, r₂) ← parseInst (← k.toNat?) r₁
      let (s, r) ← parseStmt tags r₂
      pure (.callFun x f args inst s, r)
    | [] => none
  | "ret" :: rest => do
    let (t, r₀) ← parseTy tags rest
    match r₀ with
    | a :: r => pure (.ret t a, r)
    | [] => none
  | "val" :: x :: rest => do
    let (v, r₁) ← parseValue tags rest
    let (s, r) ← parseStmt tags r₁
    pure (.letVal x v s, r)
  | "try" :: x :: rest => do
    let (t, r₀) ← parseTy tags rest
    match r₀ with
    | y :: r₁ =>
      let (s, r) ← parseStmt tags r₁
      pure (.tryOk x t y s, r)
    | [] => none
  | "mt" :: y :: tag :: z :: rest => do
    let (a, r₁) ← parseStmt tags rest
    let (b, r₂) ← parseStmt tags r₁
    pure (.matchTag y tag z a b, r₂)
  | "nomatch" :: y :: rest => some (.noMatch y, rest)
  | "loop" :: rest => do
    let (body, r) ← parseStmt tags rest
    pure (.loop body, r)
  | _ => none

/-- The enums a line starts with, and what follows them. A variant's type may
name any of them, so the list is read twice: the first time for the tags. -/
partial def parseEnums (tags : Tags) : List String → Option (List (Name × List (Name × Ty)) × List String)
  | "enum" :: e :: n :: rest => do
    let (vs, r₁) ← parseParams tags (← n.toNat?) rest
    let (es, r) ← parseEnums tags r₁
    pure ((e, vs) :: es, r)
  | rest => some ([], rest)

partial def parseFns (tags : Tags) : List String → Option (List (Name × FunDecl) × Stmt)
  | "fn" :: f :: n :: rest => do
    let (params, r₁) ← parseParams tags (← n.toNat?) rest
    let (ret, r₂) ← parseTy tags r₁
    let (body, r₃) ← parseStmt tags r₂
    let (fs, s) ← parseFns tags r₃
    pure ((f, { params, ret, body }) :: fs, s)
  | "main" :: rest => do
    let (s, r) ← parseStmt tags rest
    if r.isEmpty then pure ([], s) else none
  | _ => none

def parseProgram (tokens : List String) :
    Option (List (Name × List (Name × Ty)) × List (Name × FunDecl) × Stmt) := do
  let (named, _) ← parseEnums (fun _ => []) tokens
  let tags : Tags := fun e => ((lookup named e).getD []).map Prod.fst
  let (es, rest) ← parseEnums tags tokens
  let (fs, s) ← parseFns tags rest
  pure (es, fs, s)

def worst (R : BEffs) : String :=
  if R.des then "Destructive" else if R.syn then "Synthesis" else if R.seq then "Sequencing" else "Pure"

def verdict (es : List (Name × List (Name × Ty))) (fs : List (Name × FunDecl)) (s : Stmt) : String :=
  let P := programOf fs es
  let names := fs.map (·.1)
  let Φ := signature P names
  if programOkB P Φ names && programConfirmedB P names && confirmedB s
      && programShapedB P names && shapedB P .void [] s then
    match check P Φ .void [] s with
    | some (R, _) => "accept " ++ worst R
    | none => "reject"
  else
    "reject"

partial def loop (stdin : IO.FS.Stream) (stdout : IO.FS.Stream) : IO Unit := do
  let line ← stdin.getLine
  if line.isEmpty then
    return
  let tokens := ((line.replace "\r" "").replace "\n" "" |>.splitOn " ").filter (· ≠ "")
  if !tokens.isEmpty then
    match parseProgram tokens with
    | some (es, fs, s) => stdout.putStrLn (verdict es fs s)
    | none => stdout.putStrLn "unparsed"
  loop stdin stdout

def main : IO Unit := do
  loop (← IO.getStdin) (← IO.getStdout)
