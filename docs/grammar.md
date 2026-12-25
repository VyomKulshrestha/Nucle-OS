# NucleScript Grammar Reference

This document defines the formal syntax and grammar of NucleScript 1.0 (`.nsl`), the domain-specific language of NucleOS. Every 1.x release accepts what it describes; [stability.md](stability.md) says what 1.x may add.

---

## EBNF Grammar

```ebnf
Program             ::= ( Declaration | ',' )*

Declaration         ::= ImportDecl
                      | PoolDecl
                      | EnumDecl
                      | StrandDecl
                      | SequenceDecl
                      | LetDecl
                      | FunctionDecl
                      | Operation
                      | PipelineDecl
                      | IfDecl
                      | ForDecl
                      | TestDecl

ImportDecl          ::= 'import' '{' ImportItemList '}' 'from' StringLiteral
ImportItemList      ::= ImportItem ( ',' ImportItem )* ','?
ImportItem          ::= Identifier ( 'as' Identifier )?

PoolDecl            ::= 'pool' Identifier ':' 'DnaPool' '{' PoolPropertyList '}'
PoolPropertyList    ::= PoolProperty ( ',' PoolProperty )* ','?
PoolProperty        ::= 'codec' ':' CodecLiteral
                      | 'redundancy' ':' MultiplierLiteral
                      | 'profile' ':' ProfileLiteral
                      | 'storage' ':' MediumLiteral 'at' TemperatureLiteral

MediumLiteral       ::= 'encapsulated' | 'capsule' | 'dnashell' | 'bone' | 'fossil' | 'silica' | 'sio2'

CodecLiteral        ::= 'YinYang' | 'yin-yang' | 'Ternary' | 'ternary-rotating' | 'ternary-rotating-cipher' | 'Fountain' | 'dna-fountain' | 'Hedges' | 'hedges' | 'YinYangScreened' | 'yin-yang-screened' | 'TernaryScreened' | 'ternary-screened'
ProfileLiteral      ::= 'Illumina' | 'Nanopore' | 'oxfordnanopore' | 'oxford-nanopore' | 'Twist' | 'twistbioscience' | 'twist-bioscience' | 'IDT' | 'idtopools' | 'idt-opools'

// A user-defined sum type -- at most one payload per variant
// (never a tuple of several), mirroring 'Ok(T)'/'Err(E)''s own shape.
// 'Result' is reserved: 'enum Result { ... }' is E-ENUM-RESERVED-NAME,
// since Result is a built-in, privileged type, not an instance of this
// general mechanism. See "Enums" below.
EnumDecl            ::= 'enum' Identifier '{' EnumVariantList '}'
EnumVariantList     ::= EnumVariant ( ',' EnumVariant )* ','?
EnumVariant         ::= Identifier ( '(' TypeExpr ')' )?

StrandDecl          ::= 'strand' Identifier ':' 'Strand' '=' StringLiteral
SequenceDecl        ::= 'seq' Identifier ':' 'Sequence' '=' StringLiteral

LetDecl             ::= 'let' Identifier ':' TypeExpr '=' Expr       // any type but 'Sequence'
                      | 'let' Identifier ':' 'Sequence' '=' 'seq' StringLiteral
                      | 'let' Identifier '=' 'seq' StringLiteral

FunctionDecl        ::= 'fn' Identifier TypeParamList? '(' FnParamList? ')' ( '->' | 'returns' ) TypeExpr '{' Declaration* '}'
                      // the return type is mandatory — a function with no
                      // meaningful return value still writes `returns Void`
                      // rather than omitting it; the parser rejects a
                      // missing '->'/'returns' clause instead of defaulting
TypeParamList       ::= '<' Identifier ( ',' Identifier )* '>'
                      // usable only as PoolState's 'Var' case below, in
                      // this function's own params/return type/body --
                      // see "Generics" below.
FnParamList         ::= FnParam ( ',' FnParam )* ','?
FnParam             ::= Identifier ':' TypeExpr

TypeExpr            ::= 'Pool' '<' PoolState ( ',' PercentLiteral )? '>'
                      | 'Strand' | 'Sequence' | 'File' | 'DnaFile' | 'Recovery' | 'Void'
                      | 'Result' '<' TypeExpr ',' TypeExpr '>'
                      | 'Str'
                      | 'Fn' '(' ( TypeExpr ( ',' TypeExpr )* )? ')' ( '->' | 'returns' ) TypeExpr FnEffectAnnotation?
                      | Identifier
                      // 'Result<T, E>' and generic 'Pool<T>' (via PoolState's
                      // 'Var' case below) are the only two generic
                      // mechanisms NucleScript has -- no general
                      // 'Type<...>' system exists; each is its own
                      // hardcoded parse path. 'Str' is meaningful only
                      // as 'Result<_, Str>''s error slot: every VFS
                      // failure is a plain message string, and there is no
                      // string arithmetic or any other place 'Str' is
                      // expected. 'Fn(...)' is a closure/function's own
                      // type -- always non-generic, usable as a 'let'
                      // annotation or a function parameter's type. The
                      // optional trailing 'FnEffectAnnotation' declares
                      // the effect ceiling a call through this type is
                      // trusted to have -- see "Effect-Annotated Function
                      // Types" below. The bare 'Identifier' case is presumed to
                      // name a user 'enum' -- the parser accepts any
                      // identifier here unconditionally, and typeck
                      // resolves/validates it against the declared 'enum'
                      // table, reporting an ordinary unresolved-name
                      // failure if it isn't one. See "Result / Error
                      // Propagation", "Generics", "Closures", and "Enums"
                      // below.

// The confirmation keywords used after 'synthesise'/'sequence'/'delete':
// 'hardware' allows synthesis and sequencing, 'synthesis' and
// 'sequencing' one each, 'physical_key' deletion -- see
// "Effect-Annotated Function Types" below.
FnEffectAnnotation  ::= 'confirm' 'hardware'
                      | 'confirm' 'synthesis'
                      | 'confirm' 'sequencing'
                      | 'confirm' 'physical_key'

PoolState           ::= 'Illumina' | 'Nanopore' | 'Twist' | 'IDT' | 'Amplified' | 'Recovered' | Identifier
                      // the bare Identifier case is only ever a name
                      // already declared in the enclosing FunctionDecl's
                      // TypeParamList -- any other identifier here is a
                      // parse error ("unknown pool profile or state"),
                      // unchanged from before generics existed.

// `if` and a `for` over a list are resolved at COMPILE TIME: the type
// checker evaluates `Condition` once, keeps only the taken branch (the
// untaken branch is checked for warnings only, much like `#[cfg(...)]`),
// and unrolls a `for` by textual substitution of `Binding` with each item.
// `for f in files of <pool>` is the one loop that runs: it walks the files
// the pool holds when the program reaches it. See
// `nucle_lang::ast::IfDecl`/`ForDecl` for the full rationale.
IfDecl              ::= 'if' Condition '{' Declaration* '}' ( 'else' '{' Declaration* '}' )?
ForDecl             ::= 'for' Identifier 'in' ( IdentOrStringList | 'files' 'of' Identifier ) '{' Declaration* '}'
IdentOrStringList   ::= ( Identifier | StringLiteral )
                      | '[' ( Identifier | StringLiteral ) ( ',' ( Identifier | StringLiteral ) )* ','? ']'

// Condition must reduce entirely to comparisons/booleans over numbers and
// probabilistic pool bindings -- there is no runtime to defer evaluation
// to. A bare `Identifier` naming a probabilistic pool binding resolves, in
// this numeric context only, to that binding's inferred error-rate percent
// (e.g. `if noisy > 0.5 { ... }` compares `noisy`'s observed error rate
// against `0.5`) -- this is the one deliberate coercion the language
// defines, in place of general field-access syntax.
Condition           ::= Condition '||' AndCondition | AndCondition
AndCondition        ::= AndCondition '&&' NotCondition | NotCondition
NotCondition        ::= '!' NotCondition | Comparison
Comparison          ::= NumericExpr ( '==' | '!=' | '<' | '>' | '<=' | '>=' ) NumericExpr
                      | '(' Condition ')'
NumericExpr         ::= NumberLiteral | Identifier

Expr                ::= 'simulate' Identifier 'under' ProfileLiteral
                      | ( 'synthesise' | 'synthesize' ) Identifier 'via' ProfileLiteral ( 'confirm' ( 'hardware' | 'synthesis' ) )?
                      | 'sequence' Identifier 'via' ProfileLiteral ( 'confirm' ( 'hardware' | 'sequencing' ) )?
                      | 'consensus_vote' '(' Identifier ',' 'coverage' ':' MultiplierLiteral ')'
                      | 'protect' Identifier 'for' Identifier
                      | StoreOp | RetrieveOp | DeleteOp
                      | Identifier '(' ExprList? ')'
                      | Identifier
                      | StringLiteral
                      | NumberLiteral
                      | '(' Expr ')'
                      | Expr ( '==' | '!=' | '<' | '>' | '<=' | '>=' ) Expr
                      | Expr '&&' Expr
                      | Expr '||' Expr
                      | '!' Expr
                      | Expr '?'
                      | MatchExpr
                      | ClosureExpr
                      | EnumConstructExpr
ExprList            ::= Expr ( ',' Expr )* ','?
                      // The boolean/comparison operators above bind exactly
                      // as in `Condition`: '||' loosest, then '&&', then
                      // unary '!', then a single non-chaining comparison,
                      // then a primary expression. There is no arithmetic
                      // ('+'/'-'/'*'/'/') -- literal numbers and a pool
                      // binding's inferred error rate are only ever compared,
                      // never combined. '?' binds tighter than comparison
                      // (like Rust: 'x? == y' means '(x?) == y') -- see
                      // "Result / Error Propagation" below.
                      //
                      // 'StoreOp'/'RetrieveOp'/'DeleteOp' appearing here
                      // (as opposed to only under 'Operation' below) reuses
                      // the exact same
                      // grammar 'store'/'retrieve'/'delete' already have
                      // as *statements*, now also usable in *expression*
                      // position (e.g. the right-hand side of a 'let') --
                      // one struct, two surface positions, per "Result /
                      // Error Propagation" below. The statement forms
                      // under 'Operation' are unaffected: the parser only
                      // ever produces this expression form after 'let x =',
                      // never at the top of a declaration.

// Destructures either a Result<T, E>-shaped Expr (Ok/Err are always its
// two variants) or a user 'enum'-shaped Expr, through one general N-arm
// engine -- arm order is free (checked by variant name, not
// position), and exhaustiveness requires either one arm per declared
// variant or a trailing '_' wildcard covering the rest. See "Pattern
// Matching" below.
MatchExpr           ::= 'match' Expr '{' MatchArmList '}'
MatchArmList        ::= MatchArm ( ',' MatchArm )* ','?
MatchArm            ::= MatchPattern '=>' Expr
MatchPattern        ::= Identifier ( '(' Identifier ')' )?
                      | '_'
                      // 'Identifier' names a variant ('Ok'/'Err' for a
                      // Result scrutinee, or one of a user enum's declared
                      // variant names) with an optional payload binding;
                      // '_' is the wildcard, valid only as the last arm.

// Constructs a user enum value directly -- 'EnumName::Variant' for a unit
// variant, 'EnumName::Variant(payload)' for a payload-carrying one. See
// "Enums" below.
EnumConstructExpr   ::= Identifier '::' Identifier ( '(' Expr ')' )?

ClosureExpr         ::= 'fn' '(' FnParamList? ')' ( '->' | 'returns' ) TypeExpr '{' Declaration* '}'
                      // An anonymous function literal -- same params/
                      // return-type/body grammar as FunctionDecl, minus
                      // the name and TypeParamList (a closure is always
                      // non-generic). Its own type is TypeExpr's 'Fn(...)'
                      // case above. See "Closures" below.

Operation           ::= StoreOp
                      | RetrieveOp
                      | DeleteOp
                      | AssertOp
                      | DecodeOp

StoreOp             ::= 'store' ( StringLiteral | Identifier ) 'into' Identifier StoreOptions?
                      | 'simulate' 'store' ( StringLiteral | Identifier ) 'into' Identifier StoreOptions?
StoreOptions        ::= '{' StoreOptionList '}'
StoreOptionList     ::= StoreOption ( ',' StoreOption )* ','?
StoreOption         ::= 'redundancy' ':' MultiplierLiteral
                      | 'coverage' ':' MultiplierLiteral
                      | 'tag' ':' StringList
                      | 'tags' ':' StringList
                      | 'expect' 'recovery' '>' PercentLiteral
                      | 'retain' ':' YearsLiteral

StringList          ::= StringLiteral
                      | '[' StringLiteral ( ',' StringLiteral )* ','? ']'

RetrieveOp          ::= 'retrieve' 'from' Identifier ( 'where' '{' QueryPredicateList '}' )?
QueryPredicateList  ::= QueryPredicate ( ',' QueryPredicate )* ','?
QueryPredicate      ::= Identifier QueryOp QueryValue

QueryOp             ::= 'contains' | '=' | '>' | '<'
QueryValue          ::= StringLiteral
                      | Identifier
                      | DateLiteral
                      | SizeBytesLiteral
                      | NumberLiteral

DeleteOp            ::= 'delete' ( StringLiteral | Identifier ) 'from' Identifier ( 'confirm' 'physical_key' )?

// Runs at `nucle run`: decodes real sequencing reads and scores them
// against the strands that were synthesized. See "Decoding real reads".
DecodeOp            ::= 'decode' 'reads' StringLiteral 'against' StringLiteral DecodeOptions?
DecodeOptions       ::= '{' DecodeOption ( ',' DecodeOption )* ','? '}'
DecodeOption        ::= 'blind'
                      | 'limit' ':' NumberLiteral
                      | 'expect' 'recovery' '>' PercentLiteral

// Evaluated at compile time with the same `Condition` grammar an `if`
// uses (see the "Control Flow" section below) -- there is no runtime to
// defer an assertion to. Valid anywhere a declaration is (not just inside
// `test { ... }`), but `nucle test` only groups the ones lexically inside
// a `TestDecl` into that test's pass/fail result; `nucle check` surfaces
// an always-false assertion anywhere as a real diagnostic regardless.
AssertOp            ::= 'assert' Condition ( ',' StringLiteral )?

// A named block run by `nucle test` against a fresh, isolated VFS
// instance per test -- see docs/stdlib.md's sibling doc, docs/errors.md's
// `E-ASSERTION-FAILED`, and the "Control Flow" section below for why
// `assert`'s condition is a compile-time evaluation, not a runtime one.
TestDecl            ::= 'test' StringLiteral '{' Declaration* '}'

PipelineDecl        ::= 'pipeline' Identifier '{' PipelineStepList '}'
PipelineStepList    ::= PipelineStep ( ',' PipelineStep )* ','?
PipelineStep        ::= 'encode' StringLiteral 'using' CodecLiteral
                      | 'protect' 'with' 'redundancy' MultiplierLiteral
                      | 'store' 'into' Identifier
                      | 'verify' 'roundtrip'

Identifier          ::= [a-zA-Z] [a-zA-Z0-9_-]*
StringLiteral       ::= '"' [^"]* '"'
NumberLiteral       ::= [0-9]+ ( '.' [0-9]+ )?
MultiplierLiteral   ::= [0-9]+ [xX]
PercentLiteral      ::= [0-9]+ ( '.' [0-9]+ )? '%'
DateLiteral         ::= [0-9]{4} '-' [0-9]{2} '-' [0-9]{2}
SizeBytesLiteral    ::= [0-9]+ ( 'mb' | 'MB' | 'kb' | 'KB' )
TemperatureLiteral  ::= '-'? [0-9]+ ( '.' [0-9]+ )? 'C'
YearsLiteral        ::= [0-9]+ ( '.' [0-9]+ )? 'y'
```

---

### Limits

Expressions, the declarations in a block and types can be nested up to 128
deep in one another, whichever of them it is: a parenthesis, an argument, an
arm of a `match`, a statement in an `if` and a type inside `Fn(...)` or
`Result<...>` each go one deeper. A closure takes two levels, one for itself
and one for the statement in it, so about 64 fit in one another. `!` and `?`
nest nothing but pile up on one expression, up to 256 with the levels above it
counted. Past either, `E-PARSE-ERROR` says so. The terms of `a && b && c` are a
list, which can be of any length.

## Storage codecs and pipeline execution

`Ternary`, `Fountain`, `YinYang`, `Hedges`, `YinYangScreened`, and
`TernaryScreened` are all executable VFS codecs.
`Hedges` decodes each sequencing read on its own, insertions and deletions
included, and keeps its parity as HEDGES strands too. The screened two are
Yin-Yang and ternary in strands a vendor can make whatever the file holds. An
order writes them for pools that say `YinYang` or `Ternary`
([hardware-providers.md](hardware-providers.md#strands-a-vendor-can-make)). A direct
`store` uses its target pool's `codec`; a pipeline uses the codec in its
`encode` step. For example:

```nsl
pool archive: DnaPool {
    codec: Fountain,
    redundancy: 4x,
    profile: Illumina
}

pipeline backup {
    encode "sample_b.txt" using Fountain,
    protect with redundancy 4x,
    store into archive,
    verify roundtrip
}
```

`nucle run` lowers this to a real `CodecKind::Fountain` VFS write and
`verify roundtrip` reads and byte-compares the stored file. The representation
records its exact Fountain parameters for later decoding. Exact recovery under
arbitrary damage is guaranteed for two lost droplets and, with outer
Reed–Solomon parity, for `2*errors + erasures <= parity_count` strands of a
stripe. Beyond that, strands that are wrong throughout, each in its own way,
are mostly corrected up to one less than the parity, and otherwise the
surviving droplets must form a full-rank equation set. See the runnable
[`fountain_roundtrip.nsl`](examples/fountain_roundtrip.nsl) example.

A pipeline's steps run in the order they are written, and every one of them
runs:

```nsl
pipeline nightly {
    encode "records.csv" using Ternary,
    protect with redundancy 4x,
    store into hot,
    store into cold,
    encode "index.csv" using YinYang,
    store into hot,
    verify roundtrip
}
```

- `encode` sets the file and codec, and `protect` the redundancy, for the
  stores after it, until the next one. Above, `records.csv` goes into both
  pools and `index.csv` into `hot`, all three at 4x.
- `verify roundtrip` reads back every file stored since the last one.
- A step written after the only store it can be meant for still applies to
  it: a store with no `encode` or `protect` before it uses the first one
  after it, and a `verify roundtrip` before any store checks the first.
- A pipeline without a `store into` step stores nothing, so it has nothing
  to verify either. The run log says so.
- A pipeline inside a function or a closure runs when the function does,
  and can store into a pool it is passed.

### Naming a file (`"genome"` / `genome`)

`store` and `delete` take a file either way, and the quotes matter:

```nsl
fn put(genome: File) returns Void {
    store genome into hot       // the file the caller passed
    store "genome" into hot     // the file called genome, whatever was passed
}
```

- A quoted name is always that file, never a variable, a parameter or a
  loop variable that has the same name.
- An unquoted name is a variable that holds a file: a `File` or `Str`, or a
  `DnaFile`. A `File` bound to a string names a file on disk, at top level
  as in a function. A `DnaFile`, which a successful `store` gives back, is
  the file in the pool: `store saved into cold` copies it out of the pool it
  is in, needing nothing on disk, and `delete saved from hot` deletes it by
  its name there. The variable of `for f in files of pool` is the same.
- An unquoted name that is no such variable means the file called that.
  Programs written for 1.0 name files this way, so it works, with an
  `E-FILE-NAME-UNDECLARED` warning, since it is also what a misspelt
  variable looks like. Quoting the name removes the warning.

### What `retrieve` lists

`retrieve from <pool> where { ... }` lists the files of the pool that meet
every condition, by name. It reports how many there are and shows the first
ten. Without `where` it lists them all.

| Condition | Holds when |
|---|---|
| `name contains "report"` | the name in the pool has that text in it, in capitals or not |
| `name = "report.csv"` | it is that file, in any folder; `"2025/report.csv"` is one in that folder |
| `type = "csv"` | the name ends in `.csv`; `contains` means the same |
| `tag contains "medical"`, `tag = "medical"` | that is one of the tags the file was stored with, in capitals or not |
| `size > 10MB`, `size < 500`, `size = 30` | the file has more, fewer or exactly that many bytes; 1KB is 1,024 |
| `date > 2025-01-31`, `<`, `=` | it was stored after, before or on that day, UTC |

Tags belong to a version of a file. Storing the file again replaces them;
renaming, migrating and `extend-fountain` keep them.

A condition on another field, or one that compares with something else, such as
`size > "big"`, holds for no file. The checker warns about it and the run says
why nothing was found. Until December 2026 only `name` and `type` filtered: a
condition on size, date or tag listed every file, and lists stopped at ten
without saying so.

### Pools are namespaces

Each declared pool is its own namespace in the VFS: `store "report.csv" into
hot` writes `hot/report.csv`. Storing the same file into `hot` and `cold` keeps
two independent replicas, each with its own codec, redundancy and version
history, rather than making the second write a new version of the first.
`delete "report.csv" from hot` removes only `hot/report.csv`, and `retrieve
from cold where { ... }` returns only files stored in `cold`. Run output and
`DnaFile` values carry the full `<pool>/<file>` path.

A pool keeps a file under the path the program writes, so
`store "2025/report.txt" into hot` is `hot/2025/report.txt` and does not
touch `hot/2026/report.txt`. `./` and `a/..` are worked out, and `\` counts
as `/`. A path that leaves the program's folder is kept under a folder that
says how it left, because `nucle restore` takes these names from DNA and
refuses to write one that climbs out of the folder it restores into:

| Path | Name in the pool |
|---|---|
| `2025/report.txt`, `./2025/report.txt`, `2025\report.txt` | `2025/report.txt` |
| `../shared/report.txt` | `_up/shared/report.txt` |
| `/srv/report.txt` | `_root/srv/report.txt` |
| `C:\data\report.txt` | `_drive/C/data/report.txt` |
| `C:report.txt` | `_cwd/C/report.txt` |
| `\\server\share\report.txt` | `_unc/server/share/report.txt` |

(A backslash in a string literal is written `\\`.) Two different paths
never get the same name. The name is worked out from the path alone, so a
program gives the same names on every machine. It is also written into the
archive header, and so into DNA, with room for 255 bytes, which is a reason
to prefer short relative paths to absolute ones.

`delete` finds a file by the path it was stored by. Earlier versions kept
only the last part of the path, which leaves two cases:

- A file name with no folder (`delete "report.txt" from hot`) also finds
  `hot/2025/report.txt` when no `hot/report.txt` is there or was during the
  run. If several files end that way the delete fails and lists them.
- A pool written by an earlier version still holds `hot/report.txt`, and
  that name still finds it. `delete "2025/report.txt" from hot` does not
  delete it, because it could have come from anywhere: the error names it.

### Storage conditions and retention (`storage` / `retain`)

```nsl
pool shelf: DnaPool { codec: Ternary, redundancy: 3x, profile: Twist, storage: bone at 25C }
pool capsule: DnaPool { codec: YinYang, redundancy: 3x, profile: Twist, storage: encapsulated at -20C }

let attempt: Result<DnaFile, Str> = store "records.csv" into shelf { retain: 10000y }
```

`storage: <medium> at <temperature>C` records where a pool's DNA is kept.
`encapsulated` (dry, anoxic capsules; Coudy et al. 2021), `bone` (DNA in
buried bone; Allentoft et al. 2012) and `silica` (silica particles; Grass et
al. 2015) are the media with published decay kinetics. `retain: <years>y` on
a `store` requires the file to stay recoverable that long: after the write,
`nucle run` takes the strands actually
written (data count, per-stripe Reed-Solomon parity, strand length), assumes
ten physical copies per sequence, and computes how long whole-file recovery
stays at or above 99.9% under Arrhenius strand breakage (see
`nucle shelf-life` and `docs/architecture.md`). It logs `✓ retain` or
`✗ retain` with that figure. An unmet requirement makes the store's
`Result` an `Err`, so a program can fall back to colder storage or more
redundancy with `match`/`?`; a statement-level store with an unmet
requirement fails the run. The file stays written either way, since rolling
back a versioned write would also remove the versions before it.

`retain` on a pool without `storage` is `E-RETAIN-WITHOUT-STORAGE`; if the pool
is a parameter or another name for one, that is only known when the program
runs, and the store fails before it writes. A
non-positive retention is `E-RETAIN-INVALID`, and a temperature below
absolute zero is `E-STORAGE-TEMPERATURE` (a warning above 100 °C).

### Simulated stores (`simulate store`)

```nsl
simulate store "records.csv" into archive { coverage: 10x, expect recovery > 99.5% }
```

writes the file's strands, puts them through the noise of the pool's profile
at `coverage` reads per strand, and reads them back. The run says whether the
file came back. No real strand is written, and exports and orders leave the
store out.

The pool never holds a simulated file, whether it is in memory or kept with
`nucle --pool-dir DIR run`: the run's last lines name the files that were only
simulated. Until then the program goes on with one as with any other.
`retrieve` and `files of` find it, `delete` removes it, and the `DnaFile` it
gives can be stored on. That stores what came back from the noisy strands, and
fails if nothing did, unless the pool really holds the same file.

A file the pool really holds under the same name stays as it is, and is the one
`retrieve` and `files of` find. The `DnaFile` a simulated store gave is still
the simulated file, and so is the name, unless the program has really stored
the file itself. So a program that simulates a file and deletes it does not
delete a real one that an earlier run left.

`expect recovery` asks how often the file comes back. The checker warns of a
target that the reads and the parity cannot meet
(`E-STORE-UNSATISFIABLE-RECOVERY`), and the run says when the file is too large
for it. Without a target, or with one that could be met, both say when the file
comes back less often than that, or than 95% of the time
(`E-STORE-UNLIKELY-RECOVERY`), and which parity would do. Of a Fountain file
they say how many came back when files were counted. None of this stops the
store.

### Decoding real reads (`decode reads`)

```nsl
decode reads "cnr/Clusters.txt" against "cnr/Centers.txt" {
    blind,
    expect recovery > 90%
}
```

Everything else in a program runs against the simulator. `decode reads`
takes reads that came off a real sequencer and decodes them: a consensus
per strand, scored against the strands that were synthesized. Both paths
are relative to the program's file. The reads can be:

- clustered, in the layout of Microsoft's Clustered Nanopore Reads
  dataset (each reference's reads in a block under a line of `=`, the
  references one per line). Each cluster's partial-order vote is
  median-polished to the reference length, and `blind` also pools and
  shuffles every read, clusters them from scratch with a merge threshold
  fitted to the reads, and decodes from those clusters;
- unlabelled, as a sequencer writes them: FASTQ, FASTA, or one read per
  line, against references in FASTA or one per line. These are always
  decoded blind; reads with bases other than A/C/G/T are counted and left
  out. A read that runs the other way is turned round, and one with
  adapters is cut to what lies between the primers, which are the 20 bases
  at each end that two or more references share; the log says how many. When the references come in several lengths, as an order sheet's
  header and data strands do, each cluster is polished to the reference
  length nearest its median read length.

The scores come from the same functions `nucle reads` uses
(`nucle_ecc::realdata`), so a program and the CLI report the same numbers
for the same files. `limit: N` scores the first N references. `expect
recovery > P%` stops the run, as a failed `store` does, unless more than P%
of the references come back exactly (counting the blind decode when there
is one); a decode inside a function stops that function the same way. A
percentage outside 0 to 100 is `E-DECODE-EXPECT-INVALID`. Reading two
local files touches no hardware, so `decode reads` is `Pure`.
[`docs/examples/real_reads.nsl`](examples/real_reads.nsl) decodes the
MinION sample that ships with the tests.

---

## Control Flow (`if` / `for`)

Before `Result<T, E>`/`?` (below) existed, NucleScript had no runtime at
all: a program compiled to a static plan (a fixed list of pool schemas,
probabilistic bindings, and store/retrieve/delete calls) which was then
executed as-is. `if` and `for` predate that feature and still fit this
model exactly -- they are **compile-time** constructs, not true runtime
branching or looping:

```nsl
pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
let noisy: Pool<Illumina, 0.35%> = simulate archive under Illumina

// `noisy` resolves to its inferred error-rate percent (0.35) in this
// numeric comparison -- the type checker evaluates the condition once,
// at compile time, and keeps only the taken branch.
if noisy > 0.1 {
    let recovered: Pool<Recovered> = consensus_vote(noisy, coverage: 10x)
} else {
    let recovered: Pool<Recovered> = consensus_vote(noisy, coverage: 2x)
}

for target in [archive] {
    store "genome.fasta" into target { redundancy: 4x }
}
```

- **`if`** only ever keeps one branch, which mirrors `#[cfg(...)]` more
  than a conditional statement. The untaken branch is still checked, on a
  copy of the checker so nothing it declares leaks out, and each error it
  holds is reported as an `E-IF-UNTAKEN-BRANCH` warning: NucleScript 1.x
  adds no new errors to programs 1.0 accepted, so this becomes an error
  only in 2.0. A failed `assert` there is not reported, since it is about
  the case where that branch runs.
- **`for`** always iterates a literal, statically-known list of identifiers
  and/or string literals -- never an open-ended `while` or a runtime
  collection. Each iteration is a fresh copy of the body in which the loop
  binding stands for that iteration's item, and each copy is type-checked
  independently. A string-literal item is a string value
  wherever the binding appears as an expression (`put(f)` with
  `for f in ["a.txt", "b.txt"]` passes each file name); an identifier item
  (a pool name, a file variable) means what it means before the loop, even
  where something in the body has the same name. Over closures (`for step in
  [first, second]`), `step()` calls the item. A `let` in the body, or in an
  `if` or a loop inside it, is rebound on every iteration, and the last
  iteration's value is visible after the loop. A parameter, a pattern or a
  `let` in the body that takes the loop variable's name hides it, and quoted
  text is never the loop variable.
- **`for f in files of pool`** is the one loop that runs. It visits the
  files `pool` holds when the program reaches it, in name order, with `f`
  a `File` bound to each as the pool holds it: `delete f from pool` deletes
  it, and `store f into other` copies it from the pool, under the same
  name, whether or not it is still on disk. The list is read before the
  first pass, so deleting or storing in the body does not change which files
  it visits. The body is checked once, and its effects are the loop's,
  whether it runs zero times or many. Names the body binds end with the
  loop; an `enum` it declares is there after it. It works inside a function too, over a pool the function is
  passed:

  ```nsl
  fn clear(target: Pool<Illumina>) returns Void {
      for f in files of target {
          delete f from target confirm physical_key
      }
  }
  ```
- `if` and a list `for` are resolved away during type checking, in the
  bodies of functions, closures and tests as well as at top level;
  `codegen`/the simulation backend only see a runtime `for` over a pool's
  files.

---

## Result / Error Propagation (`Result<T, E>` / `?`)

Unlike `if`/`for` above, this genuinely is runtime behavior -- the first
in this language. Before `Result<T, E>`/`?` existed, every `store`/`retrieve`/`delete`
either succeeded or aborted the entire program; there was no way for a
NucleScript program to observe, inspect, or recover from an operation
failure. `store`/`delete` (not `retrieve` -- see below) can now also
appear in *expression* position, producing a `Result<T, Str>` a `?`
can unwrap or propagate:

```nsl
pool primary: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
pool backup: DnaPool { codec: Ternary, redundancy: 2x, profile: Illumina }

fn archive_with_fallback() returns Result<DnaFile, Str> {
    let attempt: Result<DnaFile, Str> = store "genome.fasta" into primary
    let saved: DnaFile = attempt?
}
```

- **`store`/`delete` in expression position** reuse the exact same
  `StoreOp`/`DeleteOp` grammar the *statement* form already has -- one
  struct, two surface positions. The statement form (a bare `store ...
  into ...`/`delete ... from ...` declaration) is completely unaffected
  and keeps its original all-or-nothing abort-on-failure behavior; only
  the new expression form produces a `Result`.
- **`retrieve` is never `Result`-shaped**, even in expression position --
  it already soft-fails today (an empty match list, never a real error),
  so there is no genuine failure for a `Result` to carry.
- **`?`** unwraps a `Result<T, E>`-typed expression to `T` on success, or
  short-circuits the *enclosing function* with that `Err(E)` on failure.
  It's only valid inside a function whose own declared return type is
  `Result<_, E>` with a matching `E` (`E-TRY-OUTSIDE-RESULT-FN`/
  `E-TRY-ERROR-TYPE-MISMATCH` otherwise) -- there is no top-level `?`, and
  no coercion between different `Err` types.
- **A function's last `let` is its implicit return**, and a closure's: a
  `strand`, a `seq` or a statement after it changes nothing. A body with no
  `let` gives back the last strand or sequence it declares. A function that
  returns a `Pool<...>` or a `Result` has to end in the `let`. For a `Result`
  there are two valid shapes: still-wrapped (the
  tail's own annotation is `Result<T, E>`, matching the function's
  declared return type exactly) or already-unwrapped via `?` (the tail's
  annotation is just `T`) -- a successful unwrapped tail is automatically
  re-wrapped into `Ok(T)` at the call boundary, so a caller always sees
  an ordinary `Result<T, E>` value regardless of which shape the callee
  used internally.
- **`Str`** is the language's scalar string type. It is the standard
  `Result<_, Str>` error slot, and can also be used in bindings,
  parameters, returns, enum payloads, constructors, and match arms.
- **Effect analysis treats a `?` exactly like an `if`'s untaken branch**:
  conservatively, always. A function's effect is the join across *every*
  declaration in its body, whether or not an earlier `?` might
  short-circuit before a later one runs -- a `Destructive` operation
  after a `?` still requires confirmation, since effect analysis is
  static and never models which declarations actually execute at
  runtime.
- **`match` lets a caught `Err` be inspected directly** --
  see "Pattern Matching" below. Before that existed, a caught `Err` could only be
  produced and propagated, never branched on from within the same
  program; building on it (retrying a different pool, logging why) needed
  a second, independent function call from the caller.
- **`Ok(<expr>)`/`Err(<str-expression>)` construct a `Result`
  directly**, rather than only ever receiving one from `store`/`delete`/a
  `Result`-returning call. `Ok(...)`'s payload is any typed value
  expression -- including a literal, bound value, validated call, `?`,
  nested match, Result, enum, or Pool; its missing `Err`
  side defaults to `Str` (the only error type anywhere in the language).
  `Err(...)` accepts any expression that resolves to `Str`, including a
  literal, bound value, or `Str`-returning call. Its missing `Ok` side has
  no default, coming instead from the enclosing `let`'s annotation, a
  sibling `Ok` match arm's already-resolved type, or the enclosing
  function/closure's declared return type; a bare `Err(...)` with none of
  those reports `E-ERR-CONSTRUCTOR-AMBIGUOUS`:
  ```nsl
  fn archival_disabled() returns Result<DnaFile, Str> {
      let disabled: Result<DnaFile, Str> = Err("archival is temporarily disabled by policy")
  }
  ```
- **A statement-form `store`/`retrieve`/`delete` inside a function body
  now actually executes**, not just at the top level. Before
  this fix, a bare `store "x.txt" into pool` declaration (no `let`, not
  producing the function's return value) inside any function body was
  silently skipped by the interpreter -- present in the source, type-
  checked, but never touching the real VFS. A statement-form failure
  aborts the enclosing function unconditionally (same all-or-nothing
  contract the top-level statement form always had), which a caller
  catches via the ordinary `?`/`match` machinery if that function itself
  returns `Result<_, _>`.
- **A top-level `let` runs what it is bound to, whatever its type.** A
  call runs the function's body, stores and deletes included, whether it
  returns `Void`, a `Result`, a `File`, a pool or anything else, the same as
  it would inside a function.
- **A `File`/`Str`-typed parameter now carries its real argument value
  at runtime**, rather than being an inert, type-checked-only
  label. `store <identifier> into <pool>`'s "file variable" syntax (an
  identifier instead of a string literal) resolves that identifier
  through the callee's own bound parameters, so a function like
  `fn archive_named(name: File) returns Result<DnaFile, Str> { store
  name into archive ... }` called as `archive_named("genome.fasta")`
  really does store `genome.fasta`, not a file literally named `name`. See
  "Naming a file" above for what else a name can hold.

See [docs/errors.md](errors.md) for the six new `E-TRY-*`/`E-BINDING-
RESULT-*`/`E-RETURN-TYPE-*` codes plus `E-OK-CONSTRUCTOR-INVALID`/
`E-ERR-CONSTRUCTOR-INVALID`/`E-ERR-CONSTRUCTOR-AMBIGUOUS`, and
[`docs/examples/result_fallback_store.nsl`](examples/result_fallback_store.nsl)
for a complete, runnable example.

---

## Error rates across functions

A pool's type can say how many of its bases are read wrong: `Pool<Nanopore,
5%>`. The checker knows the rate of every pool a program makes, and carries it
through calls:

```nsl
fn vote(noisy: Pool<Nanopore>) returns Pool<Recovered> {
    let voted: Pool<Recovered> = consensus_vote(noisy, coverage: 10x)
}
let reads: Pool<Nanopore, 5%> = simulate archive under Nanopore
let clean: Pool<Recovered> = vote(reads)
assert clean < 0.2        // 0.18%, by the body of `vote`
```

- **A parameter's rate is the most errors it may have.** Passing a pool with
  more is `E-ARG-RATE-MISMATCH`; one with fewer is fine. An `if` on the
  parameter goes by the rate its type gives, for every call.
- **A profile without a rate has its own.** `Pool<Nanopore>` is a pool at 5%,
  as every pool straight from that instrument is.
- **A return type's rate is the most the body may give back**
  (`E-RETURN-RATE-MISMATCH`). Left out, it is worked out from the body for the
  pools each call passes, following the functions it calls for some way. The
  same holds of a closure bound by a `let`, and of a pool in a `Result`. Of a
  closure that is a parameter, or that a call gave back, only the type is
  known, so the rate of what it gives back is not.
- **A rate that nothing gives is not known**, which is not 0%: that of a
  `Pool<Recovered>` parameter, for one. A condition or a type that needs it is
  `E-RATE-UNKNOWN`. Since the branch of an `if` is chosen when the program is
  checked, it is then the one for 0%; an `assert` is not checked.

All of these are warnings, because NucleScript 1.0 took every rate that was
left out for 0% and believed the rest. So is an `assert` or an annotation that
only held for that reason.

## Generics (`fn name<T>(...)`)

A function generic over `Pool<T>`'s profile — the actual motivating pain
point: without this, the same logic needs one hardcoded copy per profile
(`Illumina`/`Nanopore`/`Twist`/`IDT`), since `Pool<Illumina>` and
`Pool<Nanopore>` are different concrete types with no shared supertype.

```nsl
pool illumina_archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }
pool nanopore_archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Nanopore }

fn recover_from<P>(source: Pool<P>) returns Pool<Recovered> {
    let recovered: Pool<Recovered> = consensus_vote(source, coverage: 10x)
}

let noisy_illumina: Pool<Illumina, 0.35%> = simulate illumina_archive under Illumina
let recovered_a: Pool<Recovered> = recover_from(noisy_illumina)

let noisy_nanopore: Pool<Nanopore, 5%> = simulate nanopore_archive under Nanopore
let recovered_b: Pool<Recovered> = recover_from(noisy_nanopore)
```

`recover_from` is declared and type-checked once, treating `P` as an
opaque, unresolved placeholder (`PoolState::Var("P")`), and not through
any runtime mechanism (`P` never exists once type-checking finishes; the
interpreter that runs `Result<T,E>`/`?`'s function calls has no notion of
"generic" at all). A call that fixes every type parameter to a real
profile also checks the body once more with them substituted (see the
last bullet below).
At each call site, `P` is **unified** against that call's real argument:
the first `Pool<T>`-typed argument in a call binds `T`, and any later
argument using the same `T` must agree or the call is rejected
(`E-TYPE-PARAM-CONFLICT`). The resolved binding is then substituted into
the return type for that specific call, so `recover_from(noisy_illumina)`
and `recover_from(noisy_nanopore)` above both type-check as
`Pool<Recovered>`, from the exact same declaration.

- **Scope is deliberately narrow**: a type parameter is usable only as
  the state slot inside `Pool<T>` (parameters, the return type, and
  `let` annotations inside the body) — not on `Strand`/`Sequence`/
  `Result`/anything else. A type parameter that no argument binds is a
  real error (`E-TYPE-PARAM-UNRESOLVED`), not silently left generic —
  unless it's resolved explicitly (see below).
- **Explicit type-argument syntax, `name::<Illumina>(...)`**,
  for the one shape inference alone can't resolve: a type parameter that
  appears *only* inside a `Fn(...)`-typed parameter's own signature,
  never as a directly `Pool<P>`-shaped argument. An explicit argument
  that later disagrees with what an ordinary argument would infer
  reports the same `E-TYPE-PARAM-CONFLICT` a conflicting pair of ordinary
  arguments already does; the wrong number of explicit arguments reports
  `E-TYPE-PARAM-ARITY`:
  ```nsl
  fn recover_generically<P>(source: Pool<Illumina, 0.35%>, recover_fn: Fn(Pool<P, 0.35%>) -> Pool<Recovered>) returns Pool<Recovered> {
      let recovered: Pool<Recovered> = recover_fn(source)
  }
  let recovered: Pool<Recovered> = recover_generically::<Illumina>(noisy_illumina, fn<P>(source: Pool<P, 0.35%>) -> Pool<Recovered> {
      let recovered: Pool<Recovered> = consensus_vote(source, coverage: 10x)
  })
  ```
- **No trait-bound-style constraints exist**, because nothing in the
  type system needs one — every operation a `Pool<T>`-typed value can be
  used for already works identically across all three profiles (effect
  classification never depends on profile at all).
- **Profile-specific checks run per instantiation.** Some diagnostics
  depend on a concrete profile (`E-SIMULATE-CLEANER` compares its error
  rate) and cannot fire against an abstract `P`. So a call
  that fixes every type parameter to a real profile checks the body again
  with those profiles substituted, and reports, at the call, each
  diagnostic only that concrete check raises, prefixed with the instance
  and the line in the body:

  ```
  warning [E-SIMULATE-CLEANER]: in archive<P = Nanopore>, line 4: the result has the 0.35% error of Illumina, though 'target' is a Nanopore pool with 5%; simulate it under its own profile to keep that
  ```

  The same body called with `Pool<Illumina>` raises nothing. A generic
  function calling another passes its profile through (the message
  nests: `in archive_twice<Q = Nanopore>, line 7: in archive<P =
  Nanopore>, line 4: ...`), a generic closure is instantiated when its
  enclosing generic function is, and a recursive generic function is
  instantiated once per profile. A call checks each instance it leads to
  once, so a complaint about one that several paths of calls reach is made
  for the first of them. A call from inside another generic
  body, where the argument's profile is still abstract, is checked when
  that body is instantiated.

See [docs/errors.md](errors.md) for `E-TYPE-PARAM-CONFLICT`/`E-TYPE-PARAM-
UNRESOLVED`/`E-TYPE-PARAM-ARITY`, and
[`docs/examples/generic_pool_recovery.nsl`](examples/generic_pool_recovery.nsl)
(a generic closure nested inside a generic function) and
[`docs/examples/explicit_type_args_and_file_param.nsl`](examples/explicit_type_args_and_file_param.nsl)
(the explicit-type-argument-required case) for complete, runnable
examples.

---

## Enums (`enum` declarations)

NucleScript's only sum type used to be `Result<T, E>`, closed to exactly
two built-in variants, so `match` never needed a general exhaustiveness
algorithm. `enum` adds a real user-defined sum type, and `match` is one
general engine that handles both `Result` (as a built-in, privileged
2-variant pseudo-enum) and a real user `enum` uniformly:

```nsl
enum RecoveryPlan {
    Retry,
    Fallback,
    GiveUp(Str),
}

let plan: RecoveryPlan = RecoveryPlan::Fallback
```

- **A payload can be a closure** (`Run(Fn() -> Void)`). It is checked
  like a closure passed to a `Fn` parameter, so `Run(Fn() -> Void confirm
  physical_key)` holds its closure to that ceiling where the value is
  built, and the arm that takes it out (`Run(step) => step()`) can call it
  or pass it on. With no ceiling on the payload type, the closure counts as
  doing anything once it is out of the enum.
- **An enum belongs to the body that declares it**, or to the program if it
  is at the top level. Declare one that a signature names at the top level.
  A function whose own `enum L` is in its body can still take or return an
  `L`, but if another body has a different `enum L`, a value of one can turn
  up where the other is meant. A `match` it can reach is an
  `E-ENUM-NAME-CLASH` warning. A closure it carries has only the ceilings
  they share, and the run stops if no arm takes the variant, or if the arm
  uses what it carries and that is of another kind.
- **At most one payload per variant** (`Variant` or `Variant(Type)`,
  never a tuple of several) -- mirroring `Ok(T)`/`Err(E)`'s own existing
  shape. Tuple/struct variants don't exist.
- **`Result` is a reserved name** -- `enum Result { ... }` is
  `E-ENUM-RESERVED-NAME`, since `Result` stays a distinct, privileged
  built-in (see "Deliberate non-unification," below), not an instance of
  this general mechanism.
- **`EnumName::Variant`/`EnumName::Variant(payload)` construct a value.**
  The `::` token is the same one turbofish uses
  (`name::<Illumina>(...)`); the two are unambiguous by one token of
  lookahead — turbofish's `::` is always followed by `<`, a variant
  reference's `::` is always followed by an identifier. A payload's
  presence/absence and type must match the variant's own declaration
  exactly (`E-ENUM-CONSTRUCT-PAYLOAD-MISMATCH` otherwise).
- **Deliberate non-unification with `Result`/`Ok`/`Err`**: `enum` is a
  parallel mechanism, not `Result`'s generalization. `Ok(...)`/`Err(...)`
  keep their own dedicated, unprefixed construction syntax and
  `Value::Result`'s own runtime representation, untouched. `Err(...)`
  requires a `Str`-typed payload (a literal, bound `Str`, or `Str`-returning
  call), while a user enum variant uses whatever payload type its declaration
  specifies; every existing `.nsl` file's bare `Ok(x)`/`Err("msg")` keeps
  working unchanged. The
  unification the user-facing behavior actually gets is entirely at the
  **matching** layer (below) — construction and runtime storage for
  `Result` and a user `enum` stay genuinely distinct.

See [docs/errors.md](errors.md) for `E-ENUM-DUPLICATE`/`E-ENUM-NAME-CLASH`/
`E-ENUM-RESERVED-NAME`/`E-ENUM-EMPTY`/`E-ENUM-VARIANT-DUPLICATE`/
`E-ENUM-CONSTRUCT-UNKNOWN-ENUM`/`E-ENUM-CONSTRUCT-UNKNOWN-VARIANT`/
`E-ENUM-CONSTRUCT-PAYLOAD-MISMATCH`.

---

## Pattern Matching (`match` / `Ok` / `Err` / user enums)

Before `match` existed, a caught `Err` could
only be inspected by a second, independent function call from the
caller, never branched on from within the same function. `match`
destructures a `Result<T, E>`-shaped expression, or a real
user-`enum`-shaped one, binding each arm's payload to a name visible only
within that arm:

```nsl
pool primary: DnaPool { codec: Ternary, redundancy: 2x, profile: Illumina }
pool secondary: DnaPool { codec: Ternary, redundancy: 2x, profile: Illumina }

fn archive_with_fallback() returns Result<DnaFile, Str> {
    let attempt: Result<DnaFile, Str> = store "sample_a.txt" into primary
    let saved: DnaFile = match attempt {
        Ok(file) => file,
        Err(reason) => (store "sample_b.txt" into secondary)?
    }
}
```

- **One general engine handles both scrutinee kinds** --
  `check_match` resolves what's being matched to either the built-in
  `Result` pseudo-enum (its declared variants are always exactly `Ok(T)`/
  `Err(E)`) or a real, looked-up `EnumDecl`, then runs the same
  exhaustiveness/dispatch logic either way. A scrutinee that resolves to
  neither (e.g. a bare `Pool<...>` binding) is
  `E-MATCH-UNRECOGNIZED-SCRUTINEE` (renamed from the earlier
  `E-MATCH-NOT-RESULT`, since "not `Result`" is no longer the whole
  story).
- **Arm order is free, checked by variant name, not position** -- a
  deliberate behavior change from an earlier version of the language,
  when `Ok` had to come
  first and `Err` second. `match r { Err(e) => ..., Ok(v) => ... }` is
  now exactly as valid as the reverse.
- **Exhaustiveness**: every declared variant needs exactly one matching
  arm, or a trailing wildcard `_` (which must be last) covers whatever
  isn't named — `E-MATCH-NON-EXHAUSTIVE`/`E-MATCH-ARM-AFTER-WILDCARD`/
  `E-MATCH-DUPLICATE-ARM`/`E-MATCH-UNKNOWN-VARIANT` cover the ways this
  can go wrong. For a 2-variant `Result` match this is unchanged from
  before (both `Ok` and `Err` still need covering, one way or another);
  for a 3+-variant user `enum` it's the first place NucleScript actually
  enforces exhaustiveness.
- **Every present arm must unify to one type**, which becomes the whole
  `match` expression's type -- usable directly as a `let`'s RHS, exactly
  like a function call or any other expression
  (`E-MATCH-ARM-TYPE-MISMATCH` otherwise). If every arm of a `Result`
  match happens to still be `Result`-shaped (none used `?`), the match's
  own value is itself a still-wrapped `Result` a caller can `?`/re-match
  later. Pools are the one exception to exact equality: arms producing
  pools in the same state join at the **worse** error rate, so
  `match depth { Shallow => consensus_vote(reads, coverage: 2x), Deep(_)
  => consensus_vote(reads, coverage: 30x) }` is a `Pool<Recovered>`
  carrying the 2x rate. The type promises only the noise every branch can
  guarantee. A pool-valued `match` binding is a probabilistic pool like
  any other, so `if`/`assert` conditions and a function's pool return
  check can read its rate.
- **An arm's body is one typed expression** (`E-MATCH-ARM-UNTYPABLE`
  otherwise): a scalar literal/binding/call, the pattern's own bound name
  (`Ok(file) => file`, or `Info(msg) => msg` for a user enum whose
  variant shares its payload type); `Ok(<pattern>)`/`Err(<pattern>)`
  re-wrapping the arm's own bound value (using the scrutinee's *declared*
  variant list for the missing side's type -- no dependency on a
  sibling arm's own resolved value); the general
  `EnumName::Variant(<pattern>)` re-wrap for a user enum; `?` applied to
  a fallible expression (checked against the *enclosing function's*
  return type); **a nested `match`** --
  accepted whatever `check_match` itself resolves the inner match to,
  Result-shaped, enum-shaped, Pool-shaped, or already bare/unwrapped, not
  just Result-shaped as originally built; a still-wrapped
  `Result`-shaped expression; an enum-shaped expression; or a
  `Pool<...>`-shaped expression.
  A pool that the pattern binds is one there like any other: `Has(p) =>
  store "a.txt" into p` stores into the pool that was put in, whatever the
  program calls `p`.
- **Composability with `?` and nested `match`**: a `match`'s scrutinee
  can itself be another `match` expression (`match (match a {...}) {...}`
  ), and `?` applies directly to a `match` expression's own result
  (`(match a {...})?`) -- both fall out of `infer_result_expr`/
  `infer_scrutinee_kind` recognizing a nested `match` as potentially
  Result-/enum-shaped, benefiting every caller (`check_try`, `check_
  match`'s own scrutinee check, `check_match_arm_general`) automatically:
  ```nsl
  enum RecoveryPlan { Retry, Fallback, GiveUp(Str) }

  fn archive_with_plan(plan: RecoveryPlan) returns Result<DnaFile, Str> {
      let attempt: Result<DnaFile, Str> = store "sample_a.txt" into primary
      let saved: DnaFile = match attempt {
          Ok(file) => file,
          Err(reason) => match plan {
              Retry => (store "sample_a.txt" into primary)?,
              _ => (store "sample_b.txt" into secondary)?,
          }
      }
  }
  ```
- **Arm bodies are a single expression, not a block** -- matching the
  language's existing convention that there's no bare-block-as-expression
  anywhere (`?` is the model: it wraps exactly one inner expression). An
  arm that needs a fallback operation writes it directly as its one
  expression, as `(store ... into ...)?` does above; it doesn't get its
  own local `let` sequence the way a function body does.
- **Computed error values compose normally**: a bound `Str` from a user
  enum payload, an outer match binding, or a `Str`-returning function can
  be wrapped directly with `Err(value)` whenever the surrounding
  `Result<T, Str>` context supplies the missing `Ok` type.
- **Effect analysis joins the scrutinee and every arm unconditionally**,
  the same conservative "every declaration in this join counts" rule
  `if`/`?` already follow -- a `Destructive` operation in only one arm
  still requires confirmation, since this analysis has never modeled
  "this branch might not run."

See [docs/errors.md](errors.md) for `E-MATCH-UNRECOGNIZED-SCRUTINEE`/
`E-MATCH-UNKNOWN-VARIANT`/`E-MATCH-NON-EXHAUSTIVE`/`E-MATCH-DUPLICATE-
ARM`/`E-MATCH-ARM-AFTER-WILDCARD`/`E-MATCH-ARM-TYPE-MISMATCH`/
`E-MATCH-ARM-UNTYPABLE`, and
[`docs/examples/match_result_fallback.nsl`](examples/match_result_fallback.nsl)/
[`docs/examples/recovery_plan.nsl`](examples/recovery_plan.nsl) for
complete, runnable examples (the latter exercising a user `enum`, a
nested match, and exhaustiveness via a trailing wildcard).

---

### Calling functions with pools, recovery profiles and recursion

A `Pool<Profile>` parameter accepts either a probabilistic pool expression or
the name of a declared `pool` whose profile matches; a generic `Pool<P>`
binds `P` to that pool's profile. Inside the function, `store`, `delete` and
`retrieve` against the parameter's name reach the pool the caller passed. A
`Recovery` parameter or payload accepts a recovered pool (`Pool<Recovered>`), the shape
packages export as recovery profiles. A `let` of function type bound from a
call (`let f: Fn() -> T = make_f()`) is callable as `f()`. A function body
sees the compile-time constants declared before it at top level (simulated
and recovered pools, strands, sequences), so it can pass a package's
recovery profile along; top-level run-time values such as a stored
`Result<DnaFile, Str>` are not visible inside it.

Only a declared pool holds files. A pool that `simulate`, `synthesise`,
`sequence` or `consensus_vote` gives back exists only while checking, so
storing into one, or passing one to a function that stores into the
parameter, is `E-STORE-POOL-SIMULATED`, and deleting from one is
`E-DELETE-POOL-SIMULATED`. A pool declared in the body of a function or a
closure does not exist when the program runs either. It can be simulated
there, with an `E-POOL-NESTED` warning, and nothing else.

Functions are declared at the top level, or in a `test` block for that test.
One declared inside a function or a closure, or in an `if` or a loop at top
level, cannot be called: declaring it is an `E-FUNCTION-NESTED` warning, and
calling it is `E-FUNCTION-UNDECLARED`. It never runs, so an error in its body
is a warning as well. A closure bound with `let` does that job.

Functions and closures may call themselves. Run-time nesting is capped at 64
calls: recursion that reaches a base case stays far below it, and recursion
that never does stops with "exceeded the maximum call depth" instead of
overflowing the interpreter's stack. A run makes 10,000,000 calls at most, and
stops with a message after that, since functions that call one another several
times each can come to more than any run would finish.

## Closures (`Fn(...)` / `fn(params) -> T { body }`)

`fn name<T>(...)`-style declarations are still named, top-level, and
fixed-signature — there was previously no way to write an anonymous
function, bind one to a variable, or pass one as an argument. `Fn(...)`
is a closure's own type; `fn(params) -> T { body }` in expression
position is the closure literal itself:

```nsl
pool primary: DnaPool { codec: Ternary, redundancy: 2x, profile: Illumina }

fn retry_once(attempt_fn: Fn() -> Result<DnaFile, Str>) returns Result<DnaFile, Str> {
    let attempt: Result<DnaFile, Str> = attempt_fn()
    let saved: DnaFile = match attempt {
        Ok(file) => file,
        Err(reason) => attempt_fn()?
    }
}

fn archive_with_retry() returns Result<DnaFile, Str> {
    let result: Result<DnaFile, Str> = retry_once(fn() -> Result<DnaFile, Str> {
        let attempt: Result<DnaFile, Str> = store "sample_a.txt" into primary
    })
}
```

- **Capture is real, lexical, and by snapshot** — a closure's body can
  reference any name already bound in its enclosing scope at the exact
  point of the literal (params, `let` bindings of any shape, other
  already-defined closures). This is the direct answer to the capture-
  semantics question closures were originally deferred over: "by value
  or by reference?" is moot here, because every `let` binding in
  NucleScript is single-assignment — there is no `let mut`, no
  reassignment syntax anywhere in the grammar — so there is no "later
  mutation" a by-value/by-reference distinction could ever observe.
  Capturing a `Pool<...>`/`Strand`/`Sequence` binding is likewise
  harmless-but-inert: those have no runtime representation at all (they
  stay purely compile-time-inferred), the same as passing one to an
  ordinary function parameter already is.
- **Calling a closure reuses the existing `name(args)` syntax** —
  whether `name` is a top-level `fn` or a local closure/`Fn(...)`-typed
  parameter, the call site looks identical; typeck/the runtime both
  resolve closures *before* falling back to the global function table.
  Among bindings of the same name the innermost counts, whatever its type:
  where a pattern or parameter that is no closure hides a closure, the
  call is to the global function of that name.
- **Generic closures, `fn<T>(...)`** — a closure literal can
  declare its own type-parameter list, exactly mirroring a named
  function's `fn name<T>(...)`. Since a fresh type-parameter name is only
  recognized inside a closure literal's *own* declared `<...>` list (not
  invented from thin air), a generic closure is only expressible nested
  inside an already-generic enclosing function/closure that shares the
  same type-parameter name — the closure's own call-site unification
  (`check_closure_call_args`) works exactly like a named generic
  function's:
  ```nsl
  fn recover_via_closure<P>(source: Pool<P>) returns Pool<Recovered> {
      let recover: Fn(Pool<P>) -> Pool<Recovered> = fn<P>(inner: Pool<P>) -> Pool<Recovered> {
          let recovered: Pool<Recovered> = consensus_vote(inner, coverage: 10x)
      }
      let recovered: Pool<Recovered> = recover(source)
  }
  ```
- **Self-recursion.** A `let`-bound closure can now call itself
  by its own bound name — resolved at runtime by `call_closure`
  inserting the closure under the name its `let` gave it before running
  its own body, since the closure's own `captured_env` snapshot (taken
  *before* its enclosing `let` finishes binding) never contains itself on
  its own. That holds whatever name it is called through, a parameter or
  an alias included, and the caller's name for it never hides one of the
  body's own. **Mutual recursion between two
  independently-`let`-bound closures is still impossible** — `let` is
  single-assignment and forward-reference-only capture (B must exist
  before A can capture it, and A must exist before B can capture it
  back), and there's no forward-declaration syntax to break that cycle.
  A self-recursive closure that always retries the exact same failing
  operation with no changing state recurses forever, exactly like a
  self-recursive named function with no base case would — the recursive
  call needs to do something different each time (retry a different
  target, in the example below) to actually terminate.
- **`nucle plan` lists what a closure does where it is called**, whatever
  name the call goes through: the plan follows the program from the top, into
  every function and closure, the way a run does.
- **A call carries the effect of the closure it passes.** `run(fn() -> Void {
  delete "a" from archive confirm physical_key })` is Destructive where it's
  called, though `run` alone is Pure. The closure's own operations are
  confirmed where it's written, as everywhere else.

See [docs/errors.md](errors.md) for `E-CLOSURE-RETURN-TYPE-MISMATCH`, and
[`docs/examples/closure_retry.nsl`](examples/closure_retry.nsl) for a
complete, runnable example.

---

## Effect-Annotated Function Types (`Fn(...) -> T confirm hardware` / `confirm physical_key`)

A `Fn(...)`-typed *parameter*'s own call, unlike a `let`-bound closure's,
could never have its effect analyzed accurately: the concrete closure a
caller actually passes isn't knowable at the call site inside the
function body, only at runtime, so it was always optimistically treated
as `Pure` — a real, silent gap where a genuinely `Synthesis`/
`Sequencing`/`Destructive` operation reached through an indirect closure
call could execute without the `confirm hardware`/`confirm physical_key`
that same operation would need if it were called directly. `Fn(...)`
types can now optionally declare the effect ceiling their parameter's
call is trusted to have, closing this specific gap without needing
whole-program flow analysis:

```nsl
pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }

fn archive_with_cleanup_policy(cleanup: Fn() -> Void confirm physical_key) returns Void {
    let x: Void = cleanup()
}

fn run_cleanup() returns Void {
    let purge_expired: Fn() -> Void confirm physical_key = fn() -> Void {
        delete "sample_a.txt" from archive confirm physical_key
    }
    let result: Void = archive_with_cleanup_policy(purge_expired)
}
```

- **The annotation is a ceiling, declared once on the type** — `confirm
  hardware` covers `Synthesis` and `Sequencing`, `confirm synthesis` and
  `confirm sequencing` one of them each, and `confirm physical_key` covers
  `Destructive`. A call through a parameter with a ceiling counts as
  everything the ceiling allows. No
  annotation (every `Fn(...)` type written before this feature, and any
  written without one going forward) means exactly the pre-existing
  behavior: the parameter's own call is still optimistically `Pure`, and
  no new checking applies to it — this is purely additive, opt-in syntax.
- **Soundness comes from checking every concrete binding site, not the
  call site.** Whenever a real closure is bound into an annotated slot —
  passed as an argument to an annotated parameter, or assigned to an
  annotated `let` — its own actual effect (computed the same way a
  `let`-bound closure's already is) must already be internally confirmed
  and must fall within the declared ceiling, or `E-FN-EFFECT-ARG-
  MISMATCH` reports it right there. Because every possible concrete value
  that could ever reach the parameter's own call was already checked
  wherever *it* was bound, trusting the declared ceiling at the call site
  itself is sound by induction — no need to see the real body there at
  all. This same check handles a closure captured from an enclosing
  scope (an inner closure calling an annotated outer parameter) and a
  parameter forwarded straight through as another function's compatibly
  annotated parameter, with no special-casing for either.
- **Every effect has to fit, not just the worst.** A closure that
  stores and deletes needs both `confirm hardware` and `confirm
  physical_key`, so it fits neither ceiling, and the check sees through
  the functions a closure calls, including the closures those functions
  bind themselves. An `Ok(...)` or an enum's variant holds a closure to the
  ceiling its type names, as a parameter does: `Ok(fn() -> Void { ... })` for a
  `Result<Fn() -> Void confirm hardware, Str>`, or `run(make())`, where `make`
  gives back a closure. A closure returned by a function, or bound to one
  through an unannotated `Fn` type, cannot be seen into, so it fits a
  ceiling only if the type it comes through declares one. A `Fn`
  parameter without a ceiling fits none either, passed on by name or
  called inside a closure, since a caller may pass any closure for it. See
  [docs/soundness.md](soundness.md).
- **Still a ceiling, not full hardware-request precision** — a ceiling
  can tell synthesis from sequencing (`confirm synthesis`, `confirm
  sequencing`), but hardware-request collection (`nucle hardware export`)
  never walks into a function or closure body: it runs a program that
  stores or deletes in one and asks for what happened, so ceilings don't
  change what that pipeline sees. A `synthesise` or a `sequence` that is not
  the value of a `let` at the top level is not in the batch, and the command
  says so, unless the files of the pool it asks for are.
- **`nucle plan` lists what the real closure does**, not what its ceiling
  would allow.

See [docs/errors.md](errors.md) for `E-FN-EFFECT-ARG-MISMATCH`, and
[`docs/examples/effect_annotated_closure.nsl`](examples/effect_annotated_closure.nsl)
for a complete, runnable example.

---

## Testing (`test` / `assert`)

```nsl
pool archive: DnaPool { codec: Ternary, redundancy: 3x, profile: Illumina }

test "consensus voting reduces the inferred error rate" {
    let noisy: Pool<Illumina, 0.35%> = simulate archive under Illumina
    let recovered: Pool<Recovered> = consensus_vote(noisy, coverage: 10x)
    assert recovered < noisy, "consensus_vote should reduce the error budget"
}
```

A test body sees everything the program declared at top level before it:
pools, functions, enums, and top-level `let` bindings, including simulated
pools, so a test can assert on a pool the program itself built
(`assert recovered < noisy`). A test's own `let`s stay private to that test.
When it runs, the program's own statements run first, those written after the
test included, but its names keep the meaning they have where the test is: a
closure bound further down does not answer for a function the test calls.

`nucle test` runs every `test { ... }` block against a fresh, isolated VFS
instance per test (real `store`/`retrieve`/`delete` operations inside a
test body execute for real). `assert`'s condition uses the exact same
`Condition` grammar an `if` does, evaluated the same way -- at compile
time, not deferred to a "runtime" phase, since NucleScript's probabilistic
properties are deterministic formulas computed at compile time already,
not something measured empirically. A test fails if any assertion inside
it evaluates false, or if a real VFS operation inside it errors at
execution time; a test whose body has a genuine compile error (anything
other than a failed assertion) aborts the whole run and is reported the
same way `nucle check` would report it, not folded into that one test's
result. So does an assertion that fails outside of every test, which is the
program's own. See [docs/errors.md](errors.md) for `E-ASSERTION-FAILED` and the
shared `E-CONDITION-*` codes.

---

## Documentation (`///`)

```nsl
/// Archives a file with the given recovery guarantee.
fn archive(data: File, target: Pool<Illumina>, guarantee: Recovery) returns DnaFile {
    let plan: DnaFile = protect data for guarantee
    store plan into target
}
```

A `///` line immediately preceding a `pool`/`strand`/`seq`/`fn`/`enum`/`pipeline`
declaration attaches as that declaration's documentation (consecutive
`///` lines join into one `\n`-separated string); `nucle doc` renders
every declaration of those six kinds to Markdown, with or without a
`///` comment -- undocumented ones just get a signature and effect, no
description paragraph. A `///` comment immediately before anything else
(a `let`, an operation, an `if`/`for`/`test`) is a parse error naming the
offending keyword, not a silent no-op -- there's no field on those
declarations to attach it to, so writing one there is always a mistake
worth surfacing rather than documentation that quietly went nowhere. See
[docs/architecture.md](architecture.md) for how `nucle doc` is
implemented (`docgen.rs`).

---

## Formatting Conventions

1. **Comments**: Start with `//` and extend to the end of the line. A
   `///` comment (see "Documentation" above) is a distinct doc comment,
   not a regular comment with an extra slash.
2. **Trailing Commas**: Allowed and encouraged in parameter lists, import lists, option sets, and query lists.
3. **Identifiers**: Case-sensitive for symbols, but keywords and codec/profile options are parsed case-insensitively.
4. **Multiplier/Percent Suffixes**: Suffixes `x`/`X` and `%` must immediately follow the numeric value without whitespace (e.g. `3x`, `0.35%`).
