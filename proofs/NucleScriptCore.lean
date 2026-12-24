/-!
# NucleScript's effect rules, proved for a core of the language

A core of NucleScript with the parts its effect rules are about:

* operations with effects and confirmations, sequencing, branches (an `if` or
  a `match`: either side may run), and loops over a pool's files (zero or
  more passes);
* named functions and closures, which take values of any type, closures with
  or without an effect ceiling included, and return one; a closure can call
  itself, and have other names;
* values that hold others: a `Result`, taken apart by `?` and `match`, and an
  enum's variants, taken apart by `match`, which may hold closures under a
  ceiling;
* declared pools, passed to functions concrete or generic over their profile;
* early ends: a `?` that meets an `Err`, or anything that fails, ends the
  function or closure it is in. Its caller gets an `Err` and may go on, if a
  `Result` is what it returns, and fails too otherwise.

The static rules give a statement two things: `R`, the effects it may have
itself, and `U`, the parameters without a ceiling whose closures it may run.
`nucle explain` reports `R` and leaves `U` to the call sites, which add the
closures they pass; an effect ceiling must also cover `U`, so it holds only
when `U` is empty and `R` is within it. These are the rules of
`nucle_lang/src/effects.rs`.

The run of a statement is a list of events: each operation's effect, whether
its confirmation was written, and the ceilings of the closure calls in
progress. `Eval` is a run that ended. `Run` is a run so far: it may have
ended, or be cut at any point, so it also covers a program that never
ends. Three theorems, for any `Run` of a statement the rules accept in a
program whose functions they accept:

* `program_effects_sound`: every event's effect is in `R`;
* `program_ceilings_sound`: every event is allowed by every ceiling in force;
* `program_confirmed`: every event carried its confirmation.

A fourth, `program_shapes_sound`, says a shaped program never reaches a
call it cannot make, a value that breaks its declared type, or a `?` or
`match` meeting a value it cannot take, and `program_returns_sound` that what
its functions give back is of the type they return. `Interpreter.lean` shows
that this list of failures is complete for the core's rules.
-/

namespace NucleScript

/-! ## Effects and ceilings -/

inductive Eff where
  | synthesis
  | sequencing
  | destructive
  deriving DecidableEq, Repr

/-- A set of effects. -/
def Effs : Type := Eff → Prop

namespace Effs

def none : Effs := fun _ => False

def all : Effs := fun _ => True

def union (a b : Effs) : Effs := fun e => a e ∨ b e

/-- Every effect in `a` is in `b`. -/
def Sub (a b : Effs) : Prop := ∀ e, a e → b e

theorem Sub.refl (a : Effs) : Sub a a := fun _ h => h

theorem Sub.trans {a b c : Effs} (h₁ : Sub a b) (h₂ : Sub b c) : Sub a c :=
  fun e h => h₂ e (h₁ e h)

theorem sub_union_left (a b : Effs) : Sub a (union a b) := fun _ h => Or.inl h

theorem sub_union_right (a b : Effs) : Sub b (union a b) := fun _ h => Or.inr h

theorem union_sub {a b c : Effs} (h₁ : Sub a c) (h₂ : Sub b c) : Sub (union a b) c :=
  fun e h => h.elim (h₁ e) (h₂ e)

end Effs

/-- `confirm hardware` covers synthesis and sequencing, `confirm
synthesis` and `confirm sequencing` one of them each, and `confirm
physical_key` covers deletion. -/
inductive Ceiling where
  | hardware
  | synthesis
  | sequencing
  | physicalKey
  deriving DecidableEq, Repr

def Ceiling.allows : Ceiling → Effs
  | .hardware => fun e => e = .synthesis ∨ e = .sequencing
  | .synthesis => fun e => e = .synthesis
  | .sequencing => fun e => e = .sequencing
  | .physicalKey => fun e => e = .destructive

/-! ## Syntax -/

/-- Operations. `confirmed` is whether the source wrote the confirmation the
operation needs; a store needs none. -/
inductive Op where
  | store
  | simulateStore
  | retrieve
  | delete (confirmed : Bool)
  | synthesise (confirmed : Bool)
  | sequence (confirmed : Bool)

def Op.effect : Op → Option Eff
  | .store => some .synthesis
  | .simulateStore => none
  | .retrieve => none
  | .delete _ => some .destructive
  | .synthesise _ => some .synthesis
  | .sequence _ => some .sequencing

def Op.confirmed : Op → Bool
  | .delete c => c
  | .synthesise c => c
  | .sequence c => c
  | _ => true

def Op.effs (o : Op) : Effs := fun e => o.effect = some e

abbrev Name := String

/-! ## Types -/

/-- A pool's profile, or a type parameter of a generic function standing
for one. -/
inductive PTy where
  | prof (p : Name)
  | var (v : Name)
  deriving DecidableEq, Repr

/-- A type. A closure's says which ceiling it is under, if any, the types of
what it takes, and the type of what it returns. A `Result`'s and an enum's list the variants the value may
still be: all of them as declared, fewer in the arms of a `match` after those
that did not match. -/
inductive Ty where
  | fn (k : Option Ceiling) (ps : List Ty) (r : Ty)
  | pool (p : PTy)
  /-- `Str`, `DnaFile`, `Void`: values with nothing inside. -/
  | base (b : Name)
  | result (t e : Ty) (rem : List Name)
  | enum (e : Name) (rem : List Name)
  deriving Repr

/-- `Result<t, e>` as written. -/
def Ty.res (t e : Ty) : Ty := .result t e ["Ok", "Err"]

/-- What a function that returns nothing is declared to return. -/
def Ty.void : Ty := .base "Void"

/-- What a type says about closures, which is all the effect rules see of it. -/
inductive Kind where
  /-- A value with no closure in it. -/
  | plain
  /-- A closure, under a ceiling or not. -/
  | closure (k : Option Ceiling)
  /-- A `Result`, whose `Ok` and `Err` hold such values. -/
  | result (t e : Kind)
  /-- A value of the enum. What its variants carry is in the declaration. -/
  | enum (e : Name)
  deriving DecidableEq, Repr

def Ty.kind : Ty → Kind
  | .fn k _ _ => .closure k
  | .pool _ => .plain
  | .base _ => .plain
  | .result t e _ => .result t.kind e.kind
  | .enum e _ => .enum e

def Kind.isClosure : Kind → Bool
  | .closure _ => true
  | _ => false

def Kind.isResult : Kind → Bool
  | .result _ _ => true
  | _ => false

/-- The ceiling a slot of this type puts on a closure bound into it. -/
def Ty.ceiling : Ty → Option Ceiling
  | .fn k _ _ => k
  | _ => none

def PTy.agree : PTy → PTy → Bool
  | .prof p, .prof q => decide (p = q)
  | _, _ => true

mutual
/-- The same type, as far as a run can tell: it no longer knows what a type
parameter stood for. -/
def Ty.agree : Ty → Ty → Bool
  | .fn k ts r, .fn k' ts' r' => decide (k = k') && agrees ts ts' && r.agree r'
  | .pool p, .pool q => p.agree q
  | .base b, .base c => decide (b = c)
  | .result t e _, .result t' e' _ => t.agree t' && e.agree e'
  | .enum e _, .enum e' _ => decide (e = e')
  | _, _ => false

def agrees : List Ty → List Ty → Bool
  | [], [] => true
  | t :: ts, t' :: ts' => t.agree t' && agrees ts ts'
  | _, _ => false
end

/-- A list of parameters, with their types. -/
abbrev Params := List (Name × Ty)

/-- The types of a list of parameters. -/
def Params.types (ps : Params) : List Ty := ps.map Prod.snd

/-- A value a `let` binds that is not a closure. -/
inductive VExpr where
  /-- A declared pool of profile `p`. -/
  | pool (p : Name)
  /-- What a `store` or `delete` gives back: a `Result<b, Str>`. The operation
  itself is the statement before. -/
  | outcome (b : Name)
  /-- A value of base type `b` written out: a string, a file's name. -/
  | lit (b : Name)
  /-- `Ok(a)`, of type `Result<t, e>`. -/
  | ok (t e : Ty) (a : Name)
  /-- `Err(a)`, of type `Result<t, e>`. -/
  | err (t e : Ty) (a : Name)
  /-- `E::tag(a)`, or `E::tag` for a variant that carries nothing. -/
  | variant (e tag : Name) (a : Option Name)

inductive Stmt where
  | op (o : Op)
  | seq (s₁ s₂ : Stmt)
  /-- An `if` or `match`: either side may run. -/
  | choice (s₁ s₂ : Stmt)
  /-- `let x: Fn(...) -> r [confirm k] = fn(p₁: T₁, ...) -> r { body }`, then
  `rest`. The closure can call itself: in `body`, `x` is the closure, unless a
  parameter has the name. -/
  | letClosure (x : Name) (k : Option Ceiling) (ps : Params) (r : Ty) (body rest : Stmt)
  /-- `let x: T [confirm k] = y`, then `rest`: another name for a value. A
  closure takes on the ceiling its new name has. -/
  | letAlias (x : Name) (k : Option Ceiling) (y : Name) (rest : Stmt)
  /-- `let x = g(a₁, ...)`, then `rest`: a call to a closure. `ts` are the
  types of what it takes and `r` of what it returns, as its type gives them; a
  run checks that the closure it finds has them. -/
  | callClosure (x g : Name) (args : List Name) (ts : List Ty) (r : Ty) (rest : Stmt)
  /-- `let x = f(a₁, ...)`, then `rest`: `inst` are the profiles the checker
  inferred for the function's type parameters, if it has any. -/
  | callFun (x f : Name) (args : List Name) (inst : List (Name × PTy)) (rest : Stmt)
  /-- `for f in files of pool { body }`: the body runs zero or more times. -/
  | loop (body : Stmt)
  /-- The end of a function or closure that returns a `t`: it gives back what
  `a` holds, its last `let`. For a `Result` that may be what its `Ok` holds. -/
  | ret (t : Ty) (a : Name)
  /-- `let x: T = v`, then `rest`, for a value that is not a closure. -/
  | letVal (x : Name) (v : VExpr) (rest : Stmt)
  /-- `let x: t = y?`, then `rest`: an `Err` in `y` ends the function here. -/
  | tryOk (x : Name) (t : Ty) (y : Name) (rest : Stmt)
  /-- An arm of a `match` on `y`, `tag(z) => s₁`, and the arms after it,
  `s₂`, which run if `y` is another variant. A wildcard arm is any other
  statement. -/
  | matchTag (y tag z : Name) (s₁ s₂ : Stmt)
  /-- The end of a `match` without a wildcard arm: no arm matched. -/
  | noMatch (y : Name)

/-- A named function: its parameters, what it returns, and its body. Named
functions capture nothing. -/
structure FunDecl where
  params : Params
  ret : Ty
  body : Stmt

/-- A program's declarations: its functions, and its enums, each with its
variants and the type of what each carries (`Void` for nothing). -/
structure Program where
  fns : Name → Option FunDecl
  enums : Name → Option (List (Name × Ty))

def PTy.subst (θ : Name → PTy) : PTy → PTy
  | .prof p => .prof p
  | .var v => θ v

/-- A type with each type parameter replaced by what `θ` says it stands
for. -/
def Ty.subst (θ : Name → PTy) : Ty → Ty
  | .fn k ts r => .fn k (ts.map (Ty.subst θ)) (r.subst θ)
  | .pool p => .pool (p.subst θ)
  | .base b => .base b
  | .result t e rem => .result (t.subst θ) (e.subst θ) rem
  | .enum e rem => .enum e rem

def lookup {α : Type} : List (Name × α) → Name → Option α
  | [], _ => none
  | (y, a) :: rest, x => if y = x then some a else lookup rest x

/-- The type of what `tag` of the enum `e` carries. An enum has no type
parameters, so a name that looks like one is a profile. -/
def Program.payload (P : Program) (e tag : Name) : Option Ty :=
  match P.enums e with
  | some vs => (lookup vs tag).map (Ty.subst .prof)
  | none => none

/-! ## Running a statement -/

/-- A value. A closure has the name it can call itself by, if it has one, its
own parameters, the type it returns, its body, the environment it captured,
and the ceilings of the slots it was bound into. -/
inductive Val where
  | closure (own : Option Name) (ps : Params) (r : Ty) (body : Stmt) (env : List (Name × Val))
    (ceilings : List Ceiling)
  | pool (p : Name)
  | base (b : Name)
  | ok (v : Val)
  | err (v : Val)
  | variant (e tag : Name) (v : Val)

abbrev Env := List (Name × Val)

/-- A value as bound into a slot: into one with a ceiling, a closure takes it
on. -/
def Val.underCeiling (v : Val) : Option Ceiling → Val
  | none => v
  | some c => match v with
    | .closure own ps r body env ks => .closure own ps r body env (c :: ks)
    | v => v

/-- The variant a value is, with what it carries; `Ok` and `Err` for a
`Result`. -/
def Val.tagOf : Val → Option (Name × Val)
  | .ok v => some ("Ok", v)
  | .err v => some ("Err", v)
  | .variant _ tag v => some (tag, v)
  | _ => none

/-- What a closure's own name adds to the environment its body runs in. -/
def selfEnv : Option Name → Val → Env
  | none, _ => []
  | some x, v => [(x, v)]

/-- What a run checks a value against where a type is declared: what a
closure takes and returns, a pool's profile (any pool for a type parameter,
which a run no longer knows), a `Result`'s or an enum's variant. A closure's own ceiling
is the effect rules' business. -/
def Conforms : Ty → Val → Prop
  | .fn _ ts r, .closure _ ps r' _ _ _ => agrees ts ps.types = true ∧ r.agree r' = true
  | .pool (.prof p), .pool q => p = q
  | .pool (.var _), .pool _ => True
  | .base b, .base c => b = c
  | .result t _ rem, .ok v => "Ok" ∈ rem ∧ Conforms t v
  | .result _ e rem, .err v => "Err" ∈ rem ∧ Conforms e v
  | .enum e rem, .variant e' tag _ => e = e' ∧ tag ∈ rem
  | _, _ => False

/-- Each argument's value, checked against its parameter's type. -/
inductive ArgsConform (ρ : Env) : List Ty → List Name → Prop
  | nil : ArgsConform ρ [] []
  | cons {t ts a as v} : lookup ρ a = some v → Conforms t v → ArgsConform ρ ts as →
      ArgsConform ρ (t :: ts) (a :: as)

/-- The values a `VExpr` may give: an operation may succeed or fail. -/
inductive EvalV (P : Program) (ρ : Env) : VExpr → Val → Prop
  | pool {p} : EvalV P ρ (.pool p) (.pool p)
  | outcomeOk {b} : EvalV P ρ (.outcome b) (.ok (.base b))
  | outcomeErr {b} : EvalV P ρ (.outcome b) (.err (.base "Str"))
  | lit {b} : EvalV P ρ (.lit b) (.base b)
  /-- A closure takes on the ceiling its type has in the `Result`. -/
  | ok {t e a v} : lookup ρ a = some v → EvalV P ρ (.ok t e a) (.ok (v.underCeiling t.ceiling))
  | err {t e a v} : lookup ρ a = some v → EvalV P ρ (.err t e a) (.err (v.underCeiling e.ceiling))
  /-- The same for the one the enum names for it. -/
  | variant {e tag a t v} : P.payload e tag = some t → lookup ρ a = some v →
      EvalV P ρ (.variant e tag (some a)) (.variant e tag (v.underCeiling t.ceiling))
  | empty {e tag t} : P.payload e tag = some t → EvalV P ρ (.variant e tag none) (.variant e tag (.base "Void"))

/-- One operation that ran. -/
structure Event where
  effect : Eff
  confirmed : Bool
  ceilings : List Ceiling

/-- Parameters bound to their arguments' values. -/
inductive BindArgs (ρ : Env) : Params → List Name → Env → Prop
  | nil : BindArgs ρ [] [] []
  | cons {p t a ps as v ρf} :
      lookup ρ a = some v → BindArgs ρ ps as ρf →
      BindArgs ρ ((p, t) :: ps) (a :: as) ((p, v.underCeiling t.ceiling) :: ρf)

/-- How a statement ended: with what follows it still to run; early, at a `?`
or a failure, so that nothing after it in the same function or closure runs;
or giving back what the function or closure returns. -/
inductive End where
  | went
  | failed
  | gave (v : Val)

/-- A value given back by something that returns a `t`: for a `Result`, one
that is none yet goes into an `Ok`, a closure under the ceiling it has there. -/
def Ty.wrap : Ty → Val → Val
  | .result _ _ _, .ok v => .ok v
  | .result _ _ _, .err v => .err v
  | .result t _ _, v => .ok (v.underCeiling t.ceiling)
  | _, v => v

/-- What a call gets from a body that returns a `t`, given how the body ended.
A failure becomes the `Err` of a `Result`. Without one to put it in, the call
fails too. -/
def End.value : End → Ty → Option Val
  | .gave v, _ => some v
  | .went, _ => some (.base "Void")
  | .failed, .result _ _ _ => some (.err (.base "Str"))
  | .failed, _ => none

/-- `Eval P ρ cs s t e`: in environment `ρ`, under the ceilings `cs` of the
closure calls in progress, `s` can run and perform the events `t`, and end as
`e` says. -/
inductive Eval (P : Program) : Env → List Ceiling → Stmt → List Event → End → Prop
  | opEffect {ρ cs o e} : o.effect = some e →
      Eval P ρ cs (.op o) [⟨e, o.confirmed, cs⟩] .went
  /-- An operation without an effect, or one that failed before it had any: a
  file that is not there, a pool that holds none. -/
  | opNothing {ρ cs o} : Eval P ρ cs (.op o) [] .went
  /-- A function may fail at any statement it comes to, for a reason the rules
  do not see: a call refused because too many are in progress, or a statement
  whose operation, the one before it here, did not work. Nothing in the
  function can catch it. -/
  | fail {ρ cs s} : Eval P ρ cs s [] .failed
  | seq {ρ cs s₁ s₂ t₁ t₂ e} : Eval P ρ cs s₁ t₁ .went → Eval P ρ cs s₂ t₂ e →
      Eval P ρ cs (.seq s₁ s₂) (t₁ ++ t₂) e
  | seqStop {ρ cs s₁ s₂ t₁ e} : Eval P ρ cs s₁ t₁ e → e ≠ .went → Eval P ρ cs (.seq s₁ s₂) t₁ e
  | choiceLeft {ρ cs s₁ s₂ t e} : Eval P ρ cs s₁ t e → Eval P ρ cs (.choice s₁ s₂) t e
  | choiceRight {ρ cs s₁ s₂ t e} : Eval P ρ cs s₂ t e → Eval P ρ cs (.choice s₁ s₂) t e
  | letClosure {ρ cs x k ps r body rest t e} :
      Eval P ((x, .closure (some x) ps r body ρ k.toList) :: ρ) cs rest t e →
      Eval P ρ cs (.letClosure x k ps r body rest) t e
  | letAlias {ρ cs x k y rest v t e} : lookup ρ y = some v →
      Eval P ((x, v.underCeiling k) :: ρ) cs rest t e → Eval P ρ cs (.letAlias x k y rest) t e
  /-- The closure runs in the environment it captured, with its own name, if
  it has one, bound to it, and its own parameters to the arguments, each
  taking on its parameter's ceiling. What it returns is checked against the
  type it returns. -/
  | callClosure {ρ cs x g args ts r rest own ps r' body ρ' ks ρa t₁ e v t₂ e'} :
      lookup ρ g = some (.closure own ps r' body ρ' ks) → agrees ts ps.types = true → r.agree r' = true →
      ArgsConform ρ ts args → BindArgs ρ ps args ρa →
      Eval P (ρa ++ (selfEnv own (.closure own ps r' body ρ' ks) ++ ρ')) (ks ++ cs) body t₁ e →
      e.value r' = some v → Conforms r' v → Eval P ((x, v.underCeiling r.ceiling) :: ρ) cs rest t₂ e' →
      Eval P ρ cs (.callClosure x g args ts r rest) (t₁ ++ t₂) e'
  /-- The body failed and returns no `Result` to say so in. -/
  | callClosureFails {ρ cs x g args ts r rest own ps r' body ρ' ks ρa t e} :
      lookup ρ g = some (.closure own ps r' body ρ' ks) → agrees ts ps.types = true → r.agree r' = true →
      ArgsConform ρ ts args → BindArgs ρ ps args ρa →
      Eval P (ρa ++ (selfEnv own (.closure own ps r' body ρ' ks) ++ ρ')) (ks ++ cs) body t e →
      e.value r' = none → Eval P ρ cs (.callClosure x g args ts r rest) t .failed
  /-- A function's arguments are checked against its parameters' types. -/
  | callFun {ρ cs x f args inst rest d ρf t₁ e v t₂ e'} : P.fns f = some d →
      ArgsConform ρ d.params.types args → BindArgs ρ d.params args ρf →
      Eval P ρf cs d.body t₁ e → e.value d.ret = some v → Conforms d.ret v →
      Eval P ((x, v.underCeiling d.ret.ceiling) :: ρ) cs rest t₂ e' →
      Eval P ρ cs (.callFun x f args inst rest) (t₁ ++ t₂) e'
  | callFunFails {ρ cs x f args inst rest d ρf t e} : P.fns f = some d →
      ArgsConform ρ d.params.types args → BindArgs ρ d.params args ρf →
      Eval P ρf cs d.body t e → e.value d.ret = none → Eval P ρ cs (.callFun x f args inst rest) t .failed
  | ret {ρ cs T a v} : lookup ρ a = some v → Eval P ρ cs (.ret T a) [] (.gave (T.wrap v))
  | loopDone {ρ cs body} : Eval P ρ cs (.loop body) [] .went
  | loopStep {ρ cs body t₁ t₂ e} : Eval P ρ cs body t₁ .went → Eval P ρ cs (.loop body) t₂ e →
      Eval P ρ cs (.loop body) (t₁ ++ t₂) e
  | loopStop {ρ cs body t e} : Eval P ρ cs body t e → e ≠ .went → Eval P ρ cs (.loop body) t e
  | letVal {ρ cs x ex rest v t e} : EvalV P ρ ex v → Eval P ((x, v) :: ρ) cs rest t e →
      Eval P ρ cs (.letVal x ex rest) t e
  /-- `?` on an `Ok` binds what it holds, checked against the declared type. -/
  | tryOk {ρ cs x ty y rest v t e} : lookup ρ y = some (.ok v) → Conforms ty v →
      Eval P ((x, v.underCeiling ty.ceiling) :: ρ) cs rest t e → Eval P ρ cs (.tryOk x ty y rest) t e
  /-- `?` on an `Err` returns from the function. -/
  | tryErr {ρ cs x ty y rest v} : lookup ρ y = some (.err v) →
      Eval P ρ cs (.tryOk x ty y rest) [] .failed
  | matchThen {ρ cs y tag z s₁ s₂ v pv t e} : lookup ρ y = some v → v.tagOf = some (tag, pv) →
      Eval P ((z, pv) :: ρ) cs s₁ t e → Eval P ρ cs (.matchTag y tag z s₁ s₂) t e
  /-- The arms after this one see `y` again, a value that is not `tag`. -/
  | matchElse {ρ cs y tag z s₁ s₂ v tag' pv t e} : lookup ρ y = some v →
      v.tagOf = some (tag', pv) → tag' ≠ tag →
      Eval P ((y, v) :: ρ) cs s₂ t e → Eval P ρ cs (.matchTag y tag z s₁ s₂) t e

/-! ## A run so far

`Eval` holds only of a run that ended. A function that deletes a file and
calls itself never ends, unless a call fails, so nothing said about its
`Eval`s says anything about what it deleted. `Run` has the same rules and one
more: a run may be cut before any statement it comes to. -/

/-- How a run stands: it ended, as in `Eval`, or it was cut with more to do. -/
inductive Status where
  | ended (e : End)
  | cut

theorem Status.cut_ne {e : End} : Status.cut ≠ .ended e := fun h => by cases h

theorem Status.ended_ne {e : End} (h : e ≠ .went) : Status.ended e ≠ .ended .went :=
  fun h' => h (by cases h'; rfl)

/-- Whether a call goes no further, given how the body it runs stands and the
type it returns: it was cut inside, or got back what is not of that type. -/
def Status.halts (T : Ty) : Status → Prop
  | .cut => True
  | .ended e => ∃ v, e.value T = some v ∧ ¬ Conforms T v

/-- `Run P ρ cs s n t st`: in environment `ρ`, under the ceilings `cs` of the
closure calls in progress, `s` can begin `n` statements, itself and those it
runs, performing the events `t`, and then stand as `st` says. The count is
what gives "still running" a meaning: a statement that can do nothing has no
`Run` that begins it and is then cut. -/
inductive Run (P : Program) : Env → List Ceiling → Stmt → Nat → List Event → Status → Prop
  | cut {ρ cs s} : Run P ρ cs s 0 [] .cut
  | opEffect {ρ cs o e} : o.effect = some e →
      Run P ρ cs (.op o) 1 [⟨e, o.confirmed, cs⟩] (.ended .went)
  | opNothing {ρ cs o} : Run P ρ cs (.op o) 1 [] (.ended .went)
  | fail {ρ cs s} : Run P ρ cs s 1 [] (.ended .failed)
  | seq {ρ cs s₁ s₂ n₁ n₂ t₁ t₂ st} : Run P ρ cs s₁ n₁ t₁ (.ended .went) → Run P ρ cs s₂ n₂ t₂ st →
      Run P ρ cs (.seq s₁ s₂) (n₁ + n₂ + 1) (t₁ ++ t₂) st
  /-- The first statement ended early, or the run was cut inside it. -/
  | seqStop {ρ cs s₁ s₂ n t st} : Run P ρ cs s₁ n t st → st ≠ .ended .went →
      Run P ρ cs (.seq s₁ s₂) (n + 1) t st
  | choiceLeft {ρ cs s₁ s₂ n t st} : Run P ρ cs s₁ n t st → Run P ρ cs (.choice s₁ s₂) (n + 1) t st
  | choiceRight {ρ cs s₁ s₂ n t st} : Run P ρ cs s₂ n t st → Run P ρ cs (.choice s₁ s₂) (n + 1) t st
  | letClosure {ρ cs x k ps r body rest n t st} :
      Run P ((x, .closure (some x) ps r body ρ k.toList) :: ρ) cs rest n t st →
      Run P ρ cs (.letClosure x k ps r body rest) (n + 1) t st
  | letAlias {ρ cs x k y rest v n t st} : lookup ρ y = some v →
      Run P ((x, v.underCeiling k) :: ρ) cs rest n t st → Run P ρ cs (.letAlias x k y rest) (n + 1) t st
  | callClosure {ρ cs x g args ts r rest own ps r' body ρ' ks ρa n₁ t₁ e v n₂ t₂ st} :
      lookup ρ g = some (.closure own ps r' body ρ' ks) → agrees ts ps.types = true → r.agree r' = true →
      ArgsConform ρ ts args → BindArgs ρ ps args ρa →
      Run P (ρa ++ (selfEnv own (.closure own ps r' body ρ' ks) ++ ρ')) (ks ++ cs) body n₁ t₁ (.ended e) →
      e.value r' = some v → Conforms r' v → Run P ((x, v.underCeiling r.ceiling) :: ρ) cs rest n₂ t₂ st →
      Run P ρ cs (.callClosure x g args ts r rest) (n₁ + n₂ + 1) (t₁ ++ t₂) st
  | callClosureFails {ρ cs x g args ts r rest own ps r' body ρ' ks ρa n t e} :
      lookup ρ g = some (.closure own ps r' body ρ' ks) → agrees ts ps.types = true → r.agree r' = true →
      ArgsConform ρ ts args → BindArgs ρ ps args ρa →
      Run P (ρa ++ (selfEnv own (.closure own ps r' body ρ' ks) ++ ρ')) (ks ++ cs) body n t (.ended e) →
      e.value r' = none → Run P ρ cs (.callClosure x g args ts r rest) (n + 1) t (.ended .failed)
  | callClosureCut {ρ cs x g args ts r rest own ps r' body ρ' ks ρa n t st} :
      lookup ρ g = some (.closure own ps r' body ρ' ks) → agrees ts ps.types = true → r.agree r' = true →
      ArgsConform ρ ts args → BindArgs ρ ps args ρa →
      Run P (ρa ++ (selfEnv own (.closure own ps r' body ρ' ks) ++ ρ')) (ks ++ cs) body n t st → st.halts r' →
      Run P ρ cs (.callClosure x g args ts r rest) (n + 1) t .cut
  | callFun {ρ cs x f args inst rest d ρf n₁ t₁ e v n₂ t₂ st} : P.fns f = some d →
      ArgsConform ρ d.params.types args → BindArgs ρ d.params args ρf →
      Run P ρf cs d.body n₁ t₁ (.ended e) → e.value d.ret = some v → Conforms d.ret v →
      Run P ((x, v.underCeiling d.ret.ceiling) :: ρ) cs rest n₂ t₂ st →
      Run P ρ cs (.callFun x f args inst rest) (n₁ + n₂ + 1) (t₁ ++ t₂) st
  | callFunFails {ρ cs x f args inst rest d ρf n t e} : P.fns f = some d →
      ArgsConform ρ d.params.types args → BindArgs ρ d.params args ρf →
      Run P ρf cs d.body n t (.ended e) → e.value d.ret = none →
      Run P ρ cs (.callFun x f args inst rest) (n + 1) t (.ended .failed)
  | callFunCut {ρ cs x f args inst rest d ρf n t st} : P.fns f = some d →
      ArgsConform ρ d.params.types args → BindArgs ρ d.params args ρf →
      Run P ρf cs d.body n t st → st.halts d.ret → Run P ρ cs (.callFun x f args inst rest) (n + 1) t .cut
  | ret {ρ cs T a v} : lookup ρ a = some v → Run P ρ cs (.ret T a) 1 [] (.ended (.gave (T.wrap v)))
  | loopDone {ρ cs body} : Run P ρ cs (.loop body) 1 [] (.ended .went)
  | loopStep {ρ cs body n₁ n₂ t₁ t₂ st} : Run P ρ cs body n₁ t₁ (.ended .went) →
      Run P ρ cs (.loop body) n₂ t₂ st → Run P ρ cs (.loop body) (n₁ + n₂ + 1) (t₁ ++ t₂) st
  | loopStop {ρ cs body n t st} : Run P ρ cs body n t st → st ≠ .ended .went →
      Run P ρ cs (.loop body) (n + 1) t st
  | letVal {ρ cs x ex rest v n t st} : EvalV P ρ ex v → Run P ((x, v) :: ρ) cs rest n t st →
      Run P ρ cs (.letVal x ex rest) (n + 1) t st
  | tryOk {ρ cs x ty y rest v n t st} : lookup ρ y = some (.ok v) → Conforms ty v →
      Run P ((x, v.underCeiling ty.ceiling) :: ρ) cs rest n t st → Run P ρ cs (.tryOk x ty y rest) (n + 1) t st
  | tryErr {ρ cs x ty y rest v} : lookup ρ y = some (.err v) →
      Run P ρ cs (.tryOk x ty y rest) 1 [] (.ended .failed)
  | matchThen {ρ cs y tag z s₁ s₂ v pv n t st} : lookup ρ y = some v → v.tagOf = some (tag, pv) →
      Run P ((z, pv) :: ρ) cs s₁ n t st → Run P ρ cs (.matchTag y tag z s₁ s₂) (n + 1) t st
  | matchElse {ρ cs y tag z s₁ s₂ v tag' pv n t st} : lookup ρ y = some v →
      v.tagOf = some (tag', pv) → tag' ≠ tag →
      Run P ((y, v) :: ρ) cs s₂ n t st → Run P ρ cs (.matchTag y tag z s₁ s₂) (n + 1) t st

/-- Every run that ended is a `Run`, so whatever holds of each `Run` holds
of each `Eval`. -/
theorem Eval.run {P ρ cs s t e} (h : Eval P ρ cs s t e) : ∃ n, Run P ρ cs s n t (.ended e) := by
  induction h with
  | opEffect he => exact ⟨_, .opEffect he⟩
  | opNothing => exact ⟨_, .opNothing⟩
  | fail => exact ⟨_, .fail⟩
  | seq _ _ ih₁ ih₂ =>
    obtain ⟨_, h₁⟩ := ih₁
    obtain ⟨_, h₂⟩ := ih₂
    exact ⟨_, .seq h₁ h₂⟩
  | seqStop _ hne ih => obtain ⟨_, h⟩ := ih; exact ⟨_, .seqStop h (Status.ended_ne hne)⟩
  | choiceLeft _ ih => obtain ⟨_, h⟩ := ih; exact ⟨_, .choiceLeft h⟩
  | choiceRight _ ih => obtain ⟨_, h⟩ := ih; exact ⟨_, .choiceRight h⟩
  | letClosure _ ih => obtain ⟨_, h⟩ := ih; exact ⟨_, .letClosure h⟩
  | letAlias hl _ ih => obtain ⟨_, h⟩ := ih; exact ⟨_, .letAlias hl h⟩
  | callClosure hl hts hr hconf hbind _ hv hc _ ih₁ ih₂ =>
    obtain ⟨_, h₁⟩ := ih₁
    obtain ⟨_, h₂⟩ := ih₂
    exact ⟨_, .callClosure hl hts hr hconf hbind h₁ hv hc h₂⟩
  | callClosureFails hl hts hr hconf hbind _ hv ih =>
    obtain ⟨_, h⟩ := ih
    exact ⟨_, .callClosureFails hl hts hr hconf hbind h hv⟩
  | callFun hf hconf hbind _ hv hc _ ih₁ ih₂ =>
    obtain ⟨_, h₁⟩ := ih₁
    obtain ⟨_, h₂⟩ := ih₂
    exact ⟨_, .callFun hf hconf hbind h₁ hv hc h₂⟩
  | callFunFails hf hconf hbind _ hv ih =>
    obtain ⟨_, h⟩ := ih
    exact ⟨_, .callFunFails hf hconf hbind h hv⟩
  | ret hl => exact ⟨_, .ret hl⟩
  | loopDone => exact ⟨_, .loopDone⟩
  | loopStep _ _ ih₁ ih₂ =>
    obtain ⟨_, h₁⟩ := ih₁
    obtain ⟨_, h₂⟩ := ih₂
    exact ⟨_, .loopStep h₁ h₂⟩
  | loopStop _ hne ih => obtain ⟨_, h⟩ := ih; exact ⟨_, .loopStop h (Status.ended_ne hne)⟩
  | letVal hv _ ih => obtain ⟨_, h⟩ := ih; exact ⟨_, .letVal hv h⟩
  | tryOk hl hc _ ih => obtain ⟨_, h⟩ := ih; exact ⟨_, .tryOk hl hc h⟩
  | tryErr hl => exact ⟨_, .tryErr hl⟩
  | matchThen hl ht _ ih => obtain ⟨_, h⟩ := ih; exact ⟨_, .matchThen hl ht h⟩
  | matchElse hl ht hne _ ih => obtain ⟨_, h⟩ := ih; exact ⟨_, .matchElse hl ht hne h⟩

theorem Run.eval_of {P ρ cs s n t st} (h : Run P ρ cs s n t st) :
    ∀ e, st = .ended e → Eval P ρ cs s t e := by
  induction h with
  | cut => intro e he; cases he
  | opEffect ho => intro e he; cases he; exact .opEffect ho
  | opNothing => intro e he; cases he; exact .opNothing
  | fail => intro e he; cases he; exact .fail
  | seq _ _ ih₁ ih₂ => intro e he; exact .seq (ih₁ _ rfl) (ih₂ e he)
  | seqStop _ hne ih => intro e he; subst he; exact .seqStop (ih e rfl) fun h => hne (by rw [h])
  | choiceLeft _ ih => intro e he; exact .choiceLeft (ih e he)
  | choiceRight _ ih => intro e he; exact .choiceRight (ih e he)
  | letClosure _ ih => intro e he; exact .letClosure (ih e he)
  | letAlias hl _ ih => intro e he; exact .letAlias hl (ih e he)
  | callClosure hl hts hr hconf hbind _ hv hc _ ih₁ ih₂ =>
    intro e he
    exact .callClosure hl hts hr hconf hbind (ih₁ _ rfl) hv hc (ih₂ e he)
  | callClosureFails hl hts hr hconf hbind _ hv ih =>
    intro e he
    cases he
    exact .callClosureFails hl hts hr hconf hbind (ih _ rfl) hv
  | callClosureCut => intro e he; cases he
  | callFun hf hconf hbind _ hv hc _ ih₁ ih₂ =>
    intro e he
    exact .callFun hf hconf hbind (ih₁ _ rfl) hv hc (ih₂ e he)
  | callFunFails hf hconf hbind _ hv ih =>
    intro e he
    cases he
    exact .callFunFails hf hconf hbind (ih _ rfl) hv
  | callFunCut => intro e he; cases he
  | ret hl => intro e he; cases he; exact .ret hl
  | loopDone => intro e he; cases he; exact .loopDone
  | loopStep _ _ ih₁ ih₂ => intro e he; exact .loopStep (ih₁ _ rfl) (ih₂ e he)
  | loopStop _ hne ih => intro e he; subst he; exact .loopStop (ih e rfl) fun h => hne (by rw [h])
  | letVal hv _ ih => intro e he; exact .letVal hv (ih e he)
  | tryOk hl hc _ ih => intro e he; exact .tryOk hl hc (ih e he)
  | tryErr hl => intro e he; cases he; exact .tryErr hl
  | matchThen hl ht _ ih => intro e he; exact .matchThen hl ht (ih e he)
  | matchElse hl ht hne _ ih => intro e he; exact .matchElse hl ht hne (ih e he)

/-- `Eval` is exactly a `Run` that ended: `Run` adds the cut runs and
nothing else. -/
theorem eval_iff_run {P ρ cs s t e} : Eval P ρ cs s t e ↔ ∃ n, Run P ρ cs s n t (.ended e) :=
  ⟨Eval.run, fun ⟨_, h⟩ => h.eval_of e rfl⟩

/-- A list in two parts with an event singled out: it is in the first part or
in the second. -/
theorem append_split {ta tb t₁ t₂ : List Event} {ev : Event} (h : ta ++ tb = t₁ ++ ev :: t₂) :
    (∃ u, ta = t₁ ++ ev :: u) ∨ ∃ u, t₁ = ta ++ u ∧ tb = u ++ ev :: t₂ := by
  rcases List.append_eq_append_iff.mp h with ⟨u, hu, hu'⟩ | ⟨u, hu, hu'⟩
  · exact Or.inr ⟨u, hu, hu'⟩
  · cases u with
    | nil => exact Or.inr ⟨[], by rw [hu, List.append_nil, List.append_nil], hu'.symm⟩
    | cons e u =>
      cases hu'
      exact Or.inl ⟨u, hu⟩

/-- A run can be cut before any of the operations it performed: what it had
performed until then is what a cut run of the same statement performs, one
that has begun fewer statements. -/
theorem Run.of_prefix {P ρ cs s n t st} (h : Run P ρ cs s n t st) :
    ∀ {t₁ ev t₂}, t = t₁ ++ ev :: t₂ → ∃ m, m < n ∧ Run P ρ cs s m t₁ .cut := by
  have none : ∀ {ρ cs s n t₁ ev t₂}, ([] : List Event) = t₁ ++ ev :: t₂ →
      ∃ m, m < n ∧ Run P ρ cs s m t₁ .cut := by
    intro ρ cs s n t₁ ev t₂ ht
    cases t₁ <;> cases ht
  induction h with
  | cut => exact none
  | opEffect _ =>
    intro t₁ ev t₂ ht
    cases t₁ with
    | nil => exact ⟨0, Nat.one_pos, .cut⟩
    | cons _ t₁ => cases t₁ <;> cases ht
  | opNothing => exact none
  | fail => exact none
  | ret _ => exact none
  | tryErr _ => exact none
  | loopDone => exact none
  | seq h₁ _ ih₁ ih₂ =>
    intro t₁ ev t₂ ht
    rcases append_split ht with ⟨_, h₁'⟩ | ⟨_, rfl, h₂'⟩
    · obtain ⟨m, hm, hr⟩ := ih₁ h₁'
      exact ⟨m + 1, by omega, .seqStop hr Status.cut_ne⟩
    · obtain ⟨m, hm, hr⟩ := ih₂ h₂'
      exact ⟨_, by omega, .seq h₁ hr⟩
  | loopStep h₁ _ ih₁ ih₂ =>
    intro t₁ ev t₂ ht
    rcases append_split ht with ⟨_, h₁'⟩ | ⟨_, rfl, h₂'⟩
    · obtain ⟨m, hm, hr⟩ := ih₁ h₁'
      exact ⟨m + 1, by omega, .loopStop hr Status.cut_ne⟩
    · obtain ⟨m, hm, hr⟩ := ih₂ h₂'
      exact ⟨_, by omega, .loopStep h₁ hr⟩
  | callClosure hl hts hr' hconf hbind h₁ hv hc _ ih₁ ih₂ =>
    intro t₁ ev t₂ ht
    rcases append_split ht with ⟨_, h₁'⟩ | ⟨_, rfl, h₂'⟩
    · obtain ⟨m, hm, hr⟩ := ih₁ h₁'
      exact ⟨m + 1, by omega, .callClosureCut hl hts hr' hconf hbind hr trivial⟩
    · obtain ⟨m, hm, hr⟩ := ih₂ h₂'
      exact ⟨_, by omega, .callClosure hl hts hr' hconf hbind h₁ hv hc hr⟩
  | callFun hf hconf hbind h₁ hv hc _ ih₁ ih₂ =>
    intro t₁ ev t₂ ht
    rcases append_split ht with ⟨_, h₁'⟩ | ⟨_, rfl, h₂'⟩
    · obtain ⟨m, hm, hr⟩ := ih₁ h₁'
      exact ⟨m + 1, by omega, .callFunCut hf hconf hbind hr trivial⟩
    · obtain ⟨m, hm, hr⟩ := ih₂ h₂'
      exact ⟨_, by omega, .callFun hf hconf hbind h₁ hv hc hr⟩
  | seqStop _ _ ih =>
    intro t₁ ev t₂ ht
    obtain ⟨m, hm, hr⟩ := ih ht
    exact ⟨_, Nat.succ_lt_succ hm, .seqStop hr Status.cut_ne⟩
  | loopStop _ _ ih =>
    intro t₁ ev t₂ ht
    obtain ⟨m, hm, hr⟩ := ih ht
    exact ⟨_, Nat.succ_lt_succ hm, .loopStop hr Status.cut_ne⟩
  | choiceLeft _ ih =>
    intro t₁ ev t₂ ht
    obtain ⟨m, hm, hr⟩ := ih ht
    exact ⟨_, Nat.succ_lt_succ hm, .choiceLeft hr⟩
  | choiceRight _ ih =>
    intro t₁ ev t₂ ht
    obtain ⟨m, hm, hr⟩ := ih ht
    exact ⟨_, Nat.succ_lt_succ hm, .choiceRight hr⟩
  | letClosure _ ih =>
    intro t₁ ev t₂ ht
    obtain ⟨m, hm, hr⟩ := ih ht
    exact ⟨_, Nat.succ_lt_succ hm, .letClosure hr⟩
  | letAlias hl _ ih =>
    intro t₁ ev t₂ ht
    obtain ⟨m, hm, hr⟩ := ih ht
    exact ⟨_, Nat.succ_lt_succ hm, .letAlias hl hr⟩
  | letVal hv _ ih =>
    intro t₁ ev t₂ ht
    obtain ⟨m, hm, hr⟩ := ih ht
    exact ⟨_, Nat.succ_lt_succ hm, .letVal hv hr⟩
  | tryOk hl hc _ ih =>
    intro t₁ ev t₂ ht
    obtain ⟨m, hm, hr⟩ := ih ht
    exact ⟨_, Nat.succ_lt_succ hm, .tryOk hl hc hr⟩
  | matchThen hl htag _ ih =>
    intro t₁ ev t₂ ht
    obtain ⟨m, hm, hr⟩ := ih ht
    exact ⟨_, Nat.succ_lt_succ hm, .matchThen hl htag hr⟩
  | matchElse hl htag hne _ ih =>
    intro t₁ ev t₂ ht
    obtain ⟨m, hm, hr⟩ := ih ht
    exact ⟨_, Nat.succ_lt_succ hm, .matchElse hl htag hne hr⟩
  | callClosureFails hl hts hr' hconf hbind _ _ ih =>
    intro t₁ ev t₂ ht
    obtain ⟨m, hm, hr⟩ := ih ht
    exact ⟨_, Nat.succ_lt_succ hm, .callClosureCut hl hts hr' hconf hbind hr trivial⟩
  | callClosureCut hl hts hr' hconf hbind _ _ ih =>
    intro t₁ ev t₂ ht
    obtain ⟨m, hm, hr⟩ := ih ht
    exact ⟨_, Nat.succ_lt_succ hm, .callClosureCut hl hts hr' hconf hbind hr trivial⟩
  | callFunFails hf hconf hbind _ _ ih =>
    intro t₁ ev t₂ ht
    obtain ⟨m, hm, hr⟩ := ih ht
    exact ⟨_, Nat.succ_lt_succ hm, .callFunCut hf hconf hbind hr trivial⟩
  | callFunCut hf hconf hbind _ _ ih =>
    intro t₁ ev t₂ ht
    obtain ⟨m, hm, hr⟩ := ih ht
    exact ⟨_, Nat.succ_lt_succ hm, .callFunCut hf hconf hbind hr trivial⟩

/-! ## The rules -/

/-- A parameter, told apart from others of its name: a closure's parameters
have a number that none in sight of it has. -/
abbrev Param := Name × Nat

/-- What a name in scope stands for: a closure whose effects `R`, used
parameters `U` and own parameters `own` are known (a closure literal, a slot
with a ceiling, an untraceable closure), a parameter without a ceiling, or a
value that is no closure, with what it may hold. `U` may name the closure's
own parameters without ceilings, which each call fills; `own` lists all of
its own parameters. -/
inductive Binding where
  | known (R : Effs) (U : List Param) (own : List Param)
  | param (p : Param)
  | data (k : Kind)

def Binding.R : Binding → Effs
  | .known R _ _ => R
  | _ => Effs.none

/-- Every parameter without a ceiling whose closure a call may run, the
closure's own included. -/
def Binding.U : Binding → List Param
  | .known _ U _ => U
  | .param p => [p]
  | .data _ => []

def Binding.own : Binding → List Param
  | .known _ _ own => own
  | _ => []

/-- The parameters in `U` that are not among `own`. -/
def outerOf (U own : List Param) : List Param := U.filter fun q => decide (q ∉ own)

/-- The parameters a call may run closures of that the call does not fill:
the enclosing function's, or an enclosing closure's. -/
def Binding.outer (b : Binding) : List Param := outerOf b.U b.own

/-- Whether the closure may call its own arguments. A parameter's closure
may. -/
def Binding.callsOwn : Binding → Bool
  | .known _ U own => U.any fun q => decide (q ∈ own)
  | .param _ => true
  | .data _ => false

/-- Whether a call must count the closures it passes: a closure with
parameters of its own, or a parameter's closure, may run them. A slot with
a ceiling may not, since a closure that calls its arguments fits none. -/
def Binding.mayCallArgs : Binding → Bool
  | .known _ _ own => !own.isEmpty
  | .param _ => true
  | .data _ => false

/-- Whether a call counts the closures it passes to parameters with a
ceiling too. A call through a parameter does, since it cannot see which of
them the closure the parameter holds runs; they fit their ceilings, so
they add effects only. -/
def Binding.addsAll : Binding → Bool
  | .param _ => true
  | _ => false

def Binding.isClosure : Binding → Bool
  | .data _ => false
  | _ => true

/-- What the closures passed to a call add to it. -/
def argEffs (b : Binding) (R : Effs) : Effs := if b.mayCallArgs then R else Effs.none

def argUses (b : Binding) (U : List Param) : List Param := if b.mayCallArgs then U else []

abbrev Ctx := List (Name × Binding)

/-- What the closures held by the parameters in `U` may do, if parameter `p`
holds closures doing at most `σ p`. -/
def bigU (σ : Param → Effs) (U : List Param) : Effs := fun e => ∃ p, p ∈ U ∧ σ p e

def Binding.sem (b : Binding) (σ : Param → Effs) : Effs := Effs.union b.R (bigU σ b.outer)

/-- What a closure the rules cannot see into stands for: it may do anything,
and call any closure passed to it. -/
def untraced : Binding := .known Effs.all [("*", 0)] [("*", 0)]

/-- What a name stands for whose value came from out of sight, and is known
only by its type. A closure's ceiling is believed: it was held to it where it
was bound. -/
def ofKind : Kind → Binding
  | .closure none => untraced
  | .closure (some c) => .known c.allows [] []
  | k => .data k

/-- What a parameter numbered `i` stands for in the body. -/
def paramBinding (i : Nat) (p : Name) (t : Ty) : Binding :=
  match t.kind with
  | .closure none => .param (p, i)
  | k => ofKind k

def paramCtx (i : Nat) : Params → Ctx
  | [] => []
  | (p, t) :: ps => (p, paramBinding i p t) :: paramCtx i ps

/-- The parameters of a list numbered `i`. -/
def owns (i : Nat) (ps : Params) : List Param := ps.map fun p => (p.1, i)

/-- What a pattern for `tag`, or `?`, takes out of a value. -/
def Binding.payload (P : Program) (b : Binding) (tag : Name) : Binding :=
  match b with
  | .data (.result t e) => if tag = "Ok" then ofKind t else ofKind e
  | .data (.enum e) => match P.payload e tag with
    | some t => ofKind t.kind
    | none => untraced
  | _ => untraced

/-- A closure with effects `R` using parameters `U` fits the ceiling `k`:
it uses no parameter without a ceiling, and every effect is allowed. -/
def Fits (k : Option Ceiling) (R : Effs) (U : List Param) : Prop :=
  ∀ c, k = some c → U = [] ∧ Effs.Sub R c.allows

/-- `A` added to `R` when `add` says so. -/
def addIf (add : Bool) (A R : Effs) : Effs := if add then Effs.union A R else R

/-- What is passed to parameters of these types: a closure for one with a
ceiling must fit it, one for a parameter without adds its effects, and with
`add` so do the ones that fit. A value that is no closure adds nothing, but
has to hold what the type says, ceilings included. -/
inductive ArgsOk (Γ : Ctx) (add : Bool) : List Ty → List Name → Effs → List Param → Prop
  | nil : ArgsOk Γ add [] [] Effs.none []
  | free {t ts a as b R U} : t.kind = .closure none → lookup Γ a = some b → b.isClosure = true →
      ArgsOk Γ add ts as R U → ArgsOk Γ add (t :: ts) (a :: as) (Effs.union b.R R) (b.outer ++ U)
  | held {t c ts a as b R U} : t.kind = .closure (some c) → lookup Γ a = some b → b.isClosure = true →
      b.U = [] → Effs.Sub b.R c.allows → ArgsOk Γ add ts as R U →
      ArgsOk Γ add (t :: ts) (a :: as) (addIf add b.R R) U
  | data {t ts a as R U} : t.kind.isClosure = false → lookup Γ a = some (.data t.kind) →
      ArgsOk Γ add ts as R U → ArgsOk Γ add (t :: ts) (a :: as) R U

/-- The type of a value a `let` binds, as far as the effect rules see it. -/
def VExpr.kind : VExpr → Kind
  | .pool _ => .plain
  | .outcome _ => .result .plain .plain
  | .lit _ => .plain
  | .ok t e _ => .result t.kind e.kind
  | .err t e _ => .result t.kind e.kind
  | .variant e _ _ => .enum e

/-- What a function or closure that returns a `T` gives back fits `T`, or what
its `Ok` holds. (A `Result` in a `Result` has to be written out: a run takes
any `Result` for the one that is returned.) -/
inductive ReturnOk (Γ : Ctx) : Ty → Name → Prop
  | same {T a R U} : ArgsOk Γ false [T] [a] R U → ReturnOk Γ T a
  | wrapped {t e rem a R U} : t.kind.isResult = false → ArgsOk Γ false [t] [a] R U →
      ReturnOk Γ (.result t e rem) a

/-- What a value is made from fits the type it goes in under. Making one runs
nothing, so a closure put into it adds no effects here: what takes it out
again counts them. -/
inductive ValueOk (P : Program) (Γ : Ctx) : VExpr → Prop
  | pool {p} : ValueOk P Γ (.pool p)
  | outcome {b} : ValueOk P Γ (.outcome b)
  | lit {b} : ValueOk P Γ (.lit b)
  | ok {t e a R U} : ArgsOk Γ false [t] [a] R U → ValueOk P Γ (.ok t e a)
  | err {t e a R U} : ArgsOk Γ false [e] [a] R U → ValueOk P Γ (.err t e a)
  | variant {e tag a t R U} : P.payload e tag = some t → ArgsOk Γ false [t] [a] R U →
      ValueOk P Γ (.variant e tag (some a))
  | empty {e tag t} : P.payload e tag = some t → t.kind = .plain → ValueOk P Γ (.variant e tag none)

/-- No binding in scope uses a parameter in `own`. -/
def Fresh (own : List Param) (Γ : Ctx) : Prop :=
  ∀ y b, (y, b) ∈ Γ → ∀ q, q ∈ b.outer → q ∉ own

/-- What a closure's own name adds to the scope of its body. -/
def selfCtx : Option Name → Binding → Ctx
  | none, _ => []
  | some x, b => [(x, b)]

/-- `Typed P Φ T Γ s R U`: in a body that returns a `T`, `s` may have the
effects `R` and run the closures of the parameters `U`. `Φ f` is the effect
of calling `f`, its own body's `R`. -/
inductive Typed (P : Program) (Φ : Name → Effs) : Ty → Ctx → Stmt → Effs → List Param → Prop
  | op {T Γ o} : Typed P Φ T Γ (.op o) o.effs []
  | seq {T Γ s₁ s₂ R₁ R₂ U₁ U₂} : Typed P Φ T Γ s₁ R₁ U₁ → Typed P Φ T Γ s₂ R₂ U₂ →
      Typed P Φ T Γ (.seq s₁ s₂) (Effs.union R₁ R₂) (U₁ ++ U₂)
  | choice {T Γ s₁ s₂ R₁ R₂ U₁ U₂} : Typed P Φ T Γ s₁ R₁ U₁ → Typed P Φ T Γ s₂ R₂ U₂ →
      Typed P Φ T Γ (.choice s₁ s₂) (Effs.union R₁ R₂) (U₁ ++ U₂)
  /-- The closure does what its body does, `Rs` and `Us`, where a call to
  itself in the body does that too. Its parameters get a number of their
  own, `i`. -/
  | letClosure {T Γ x k ps r body rest i Rb Ub Rs Us R U} : Fresh (owns i ps) Γ →
      Typed P Φ r (paramCtx i ps ++ (selfCtx (some x) (.known Rs Us (owns i ps)) ++ Γ)) body Rb Ub →
      Effs.Sub Rb Rs → (∀ q, q ∈ Ub → q ∈ Us) → Fits k Rs Us →
      Typed P Φ T ((x, .known Rs Us (owns i ps)) :: Γ) rest R U →
      Typed P Φ T Γ (.letClosure x k ps r body rest) R U
  | letAlias {T Γ x k y rest b R U} : lookup Γ y = some b → Fits k b.R b.U →
      Typed P Φ T ((x, b) :: Γ) rest R U → Typed P Φ T Γ (.letAlias x k y rest) R U
  /-- A call may do what the closure does, and what the closures passed to
  it do if it may call them. Of what it returns only the type is known. -/
  | callClosure {T Γ x g args ts r rest b R U R₂ U₂} : lookup Γ g = some b → ArgsOk Γ b.addsAll ts args R U →
      Typed P Φ T ((x, ofKind r.kind) :: Γ) rest R₂ U₂ →
      Typed P Φ T Γ (.callClosure x g args ts r rest)
        (Effs.union (Effs.union b.R (argEffs b R)) R₂) ((b.outer ++ argUses b U) ++ U₂)
  | callFun {T Γ x f args inst rest d R U R₂ U₂} : P.fns f = some d → ArgsOk Γ false d.params.types args R U →
      Typed P Φ T ((x, ofKind d.ret.kind) :: Γ) rest R₂ U₂ →
      Typed P Φ T Γ (.callFun x f args inst rest) (Effs.union (Effs.union (Φ f) R) R₂) (U ++ U₂)
  | ret {T Γ a} : ReturnOk Γ T a → Typed P Φ T Γ (.ret T a) Effs.none []
  /-- A loop may do whatever its body does, any number of times. -/
  | loop {T Γ body R U} : Typed P Φ T Γ body R U → Typed P Φ T Γ (.loop body) R U
  | letVal {T Γ x ex rest R U} : ValueOk P Γ ex → Typed P Φ T ((x, .data ex.kind) :: Γ) rest R U →
      Typed P Φ T Γ (.letVal x ex rest) R U
  /-- What `?` takes out is held to the ceiling of the type it is given, and
  stands for what it was. -/
  | tryOk {T Γ x ty y rest b R U} : lookup Γ y = some b →
      Fits ty.ceiling (b.payload P "Ok").R (b.payload P "Ok").U →
      Typed P Φ T ((x, b.payload P "Ok") :: Γ) rest R U → Typed P Φ T Γ (.tryOk x ty y rest) R U
  /-- The arm or the arms after it may run. -/
  | matchTag {T Γ y tag z s₁ s₂ b R₁ R₂ U₁ U₂} : lookup Γ y = some b →
      Typed P Φ T ((z, b.payload P tag) :: Γ) s₁ R₁ U₁ → Typed P Φ T ((y, b) :: Γ) s₂ R₂ U₂ →
      Typed P Φ T Γ (.matchTag y tag z s₁ s₂) (Effs.union R₁ R₂) (U₁ ++ U₂)
  | noMatch {T Γ y} : Typed P Φ T Γ (.noMatch y) Effs.none []

/-- Every function's body is accepted, with its effect within its
signature. -/
def ProgramOk (P : Program) (Φ : Name → Effs) : Prop :=
  ∀ f d, P.fns f = some d → ∃ R U, Typed P Φ d.ret (paramCtx 0 d.params) d.body R U ∧ Effs.Sub R (Φ f)

/-! ## What a value may do -/

/-- What is known of a value: that it is a closure doing at most `B` besides
what the closures passed to it do, which it calls only if `o`; or that it is
no closure, and holds what `k` says. -/
inductive Claim where
  | runs (B : Effs) (o : Bool)
  | holds (k : Kind)

/-- What a type claims of its values. -/
def Kind.claim : Kind → Claim
  | .closure none => .runs Effs.all true
  | .closure (some c) => .runs c.allows false
  | k => .holds k

/-- What a binding claims of the value its name has, if parameter `p` holds
closures doing at most `σ p`. -/
def Binding.claim (b : Binding) (σ : Param → Effs) : Claim :=
  match b with
  | .data k => .holds k
  | b => .runs (b.sem σ) b.callsOwn

mutual
/-- `ValOk P Φ c v`: the claim `c` is true of `v`. A closure keeps within
`B`, calls none of its arguments unless `o`, and under each of its ceilings
calls none of them and does only what the ceiling allows. What a value holds
keeps the claim of the type it is held under. -/
inductive ValOk (P : Program) (Φ : Name → Effs) : Claim → Val → Prop
  | closure {B o Γ σ own i ps r body env ks Rb Ub R U} :
      Fresh (owns i ps) Γ →
      Typed P Φ r (paramCtx i ps ++ (selfCtx own (.known R U (owns i ps)) ++ Γ)) body Rb Ub →
      Effs.Sub Rb R → (∀ q, q ∈ Ub → q ∈ U) → EnvOk P Φ Γ env σ →
      Effs.Sub (Effs.union R (bigU σ (outerOf U (owns i ps)))) B →
      (o = false → ∀ q, q ∈ U → q ∉ owns i ps) →
      (∀ c, c ∈ ks → (∀ q, q ∈ U → q ∉ owns i ps) ∧ Effs.Sub (Effs.union R (bigU σ U)) c.allows) →
      ValOk P Φ (.runs B o) (.closure own ps r body env ks)
  | pool {p} : ValOk P Φ (.holds .plain) (.pool p)
  | base {b} : ValOk P Φ (.holds .plain) (.base b)
  | ok {t e v} : ValOk P Φ t.claim v → ValOk P Φ (.holds (.result t e)) (.ok v)
  | err {t e v} : ValOk P Φ e.claim v → ValOk P Φ (.holds (.result t e)) (.err v)
  | variant {e tag t v} : P.payload e tag = some t → ValOk P Φ t.kind.claim v →
      ValOk P Φ (.holds (.enum e)) (.variant e tag v)

/-- Each name's value is what its binding claims. -/
inductive EnvOk (P : Program) (Φ : Name → Effs) : Ctx → Env → (Param → Effs) → Prop
  | nil {σ} : EnvOk P Φ [] [] σ
  | cons {x b v Γ ρ σ} : ValOk P Φ (b.claim σ) v → EnvOk P Φ Γ ρ σ →
      EnvOk P Φ ((x, b) :: Γ) ((x, v) :: ρ) σ
end

/-! ## Lemmas -/

theorem bigU_nil (σ : Param → Effs) : Effs.Sub (bigU σ []) Effs.none := by
  intro e ⟨p, hp, _⟩
  cases hp

/-- Using more parameters may do more. -/
theorem bigU_mono {σ : Param → Effs} {U V : List Param} (h : ∀ q, q ∈ U → q ∈ V) :
    Effs.Sub (bigU σ U) (bigU σ V) := by
  intro e ⟨p, hp, hσ⟩
  exact ⟨p, h p hp, hσ⟩

theorem bigU_append_left (σ : Param → Effs) (U₁ U₂ : List Param) :
    Effs.Sub (bigU σ U₁) (bigU σ (U₁ ++ U₂)) :=
  bigU_mono fun _ h => List.mem_append.mpr (Or.inl h)

theorem bigU_append_right (σ : Param → Effs) (U₁ U₂ : List Param) :
    Effs.Sub (bigU σ U₂) (bigU σ (U₁ ++ U₂)) :=
  bigU_mono fun _ h => List.mem_append.mpr (Or.inr h)

/-- Under a constant `σ`, used parameters may do at most that constant. -/
theorem bigU_const (B : Effs) (U : List Param) : Effs.Sub (bigU (fun _ => B) U) B := by
  intro e ⟨_, _, h⟩
  exact h

/-- A closure that fits a ceiling does at most what the ceiling allows,
whatever its parameters hold. -/
theorem fits_sem {R : Effs} {U : List Param} {σ : Param → Effs} {c : Ceiling}
    (hU : U = []) (hR : Effs.Sub R c.allows) : Effs.Sub (Effs.union R (bigU σ U)) c.allows := by
  intro e he
  rcases he with h₁ | h₂
  · exact hR e h₁
  · rw [hU] at h₂
    exact False.elim (bigU_nil σ e h₂)

theorem mem_toList {k : Option Ceiling} {c : Ceiling} (h : c ∈ k.toList) : k = some c := by
  cases k with
  | none => simp [Option.toList] at h
  | some c' =>
    simp [Option.toList] at h
    rw [h]

theorem mem_outerOf {q : Param} {U own : List Param} : q ∈ outerOf U own ↔ q ∈ U ∧ q ∉ own := by
  simp [outerOf, List.mem_filter]

/-- With none of its own parameters used, a closure's outer uses are all
of its uses. -/
theorem bigU_sub_outerOf {σ : Param → Effs} {U own : List Param} (h : ∀ q, q ∈ U → q ∉ own) :
    Effs.Sub (bigU σ U) (bigU σ (outerOf U own)) := by
  intro e ⟨p, hp, hσ⟩
  exact ⟨p, mem_outerOf.mpr ⟨hp, h p hp⟩, hσ⟩

theorem callsOwn_false {b : Binding} (h : b.callsOwn = false) : ∀ q, q ∈ b.U → q ∉ b.own := by
  cases b with
  | known R U own =>
    intro q hq hps
    have hany : (U.any fun q => decide (q ∈ own)) = true :=
      List.any_eq_true.mpr ⟨q, hq, decide_eq_true hps⟩
    simp only [Binding.callsOwn] at h
    rw [h] at hany
    cases hany
  | param p => simp [Binding.callsOwn] at h
  | data k => intro q hq; cases hq

theorem callsOwn_of_U_nil {b : Binding} (h : b.U = []) : b.callsOwn = false := by
  cases b with
  | known R U own =>
    simp only [Binding.U] at h
    subst h
    rfl
  | param p => simp [Binding.U] at h
  | data k => rfl

/-- A binding with no outer uses does at most its own effects. -/
theorem sem_of_outer_nil {b : Binding} {σ : Param → Effs} (h : b.outer = []) :
    Effs.Sub (b.sem σ) b.R := by
  intro e he
  rcases he with hR | ⟨q, hq, _⟩
  · exact hR
  · rw [h] at hq
    cases hq

theorem outer_of_U_nil {b : Binding} (h : b.U = []) : b.outer = [] := by
  simp [Binding.outer, outerOf, h]

theorem param_mem_outer (p : Param) : p ∈ (Binding.param p).outer := by
  simp [Binding.outer, outerOf, Binding.U, Binding.own]

theorem claim_of_isClosure {b : Binding} (h : b.isClosure = true) (σ : Param → Effs) :
    b.claim σ = .runs (b.sem σ) b.callsOwn := by
  cases b with
  | known => rfl
  | param => rfl
  | data => simp [Binding.isClosure] at h

theorem ValOk.mono {P Φ B B' o o' v} (h : ValOk P Φ (.runs B o) v) (hs : Effs.Sub B B')
    (ho : o' = false → o = false) : ValOk P Φ (.runs B' o') v := by
  cases h with
  | closure hf ht hR hU henv hb hown hc =>
    exact ValOk.closure hf ht hR hU henv (Effs.Sub.trans hb hs) (fun h' => hown (ho h')) hc

/-- Bound into a slot whose ceiling its binding fits, a value is still what
the binding claims. -/
theorem ValOk.underCeiling {P Φ} {σ : Param → Effs} {b : Binding} {v k} (h : ValOk P Φ (b.claim σ) v) (hfit : Fits k b.R b.U) :
    ValOk P Φ (b.claim σ) (v.underCeiling k) := by
  cases k with
  | none => exact h
  | some c =>
    obtain ⟨hU, hR⟩ := hfit c rfl
    cases v with
    | closure own ps r body env ks =>
      have hc : b.isClosure = true := by
        cases b with
        | known => rfl
        | param => rfl
        | data k => cases h
      rw [claim_of_isClosure hc] at h ⊢
      have hbR := sem_of_outer_nil (σ := σ) (outer_of_U_nil hU)
      cases h with
      | closure hf ht hRb hUb henv hb hown hceil =>
        have hno := hown (callsOwn_of_U_nil hU)
        refine ValOk.closure hf ht hRb hUb henv hb hown ?_
        intro c' hc'
        rcases List.mem_cons.mp hc' with heq | hin
        · subst heq
          refine ⟨hno, fun e he => hR e (hbR e (hb e ?_))⟩
          rcases he with h₁ | h₂
          · exact Or.inl h₁
          · exact Or.inr (bigU_sub_outerOf hno e h₂)
        · exact hceil c' hin
    | pool => exact h
    | base => exact h
    | ok => exact h
    | err => exact h
    | variant => exact h

/-- A value that keeps a type's claim is what a name known only by that type
stands for. -/
theorem ofKind_ok {P Φ σ k v} (h : ValOk P Φ (Kind.claim k) v) : ValOk P Φ ((ofKind k).claim σ) v := by
  cases k with
  | plain => exact h
  | result => exact h
  | enum => exact h
  | closure c =>
    cases c with
    | none => exact h.mono (fun _ _ => Or.inl trivial) (fun h' => by cases h')
    | some c => exact h.mono (fun _ h => Or.inl h) (fun _ => rfl)

theorem Kind.claim_data {k : Kind} (h : k.isClosure = false) : k.claim = .holds k := by
  cases k <;> first | rfl | simp [Kind.isClosure] at h

theorem ofKind_data {k : Kind} (h : k.isClosure = false) : ofKind k = .data k := by
  cases k <;> first | rfl | simp [Kind.isClosure] at h

theorem Ty.ceiling_of_kind {t : Ty} {c : Option Ceiling} (h : t.kind = .closure c) : t.ceiling = c := by
  cases t with
  | fn k ts r => simpa [Ty.kind, Ty.ceiling] using h
  | pool => simp [Ty.kind] at h
  | base => simp [Ty.kind] at h
  | result => simp [Ty.kind] at h
  | enum => simp [Ty.kind] at h

theorem Ty.ceiling_data {t : Ty} (h : t.kind.isClosure = false) : t.ceiling = none := by
  cases t <;> first | rfl | simp [Ty.kind, Kind.isClosure] at h

/-- An argument that fits a type keeps the type's claim. -/
theorem ArgsOk.value {P Φ Γ} {σ : Param → Effs} {add t a R U v} (h : ArgsOk Γ add [t] [a] R U)
    (hv : ∀ b, lookup Γ a = some b → ValOk P Φ (b.claim σ) v) :
    ValOk P Φ t.kind.claim v ∧ ValOk P Φ t.kind.claim (v.underCeiling t.ceiling) := by
  cases h with
  | free hk hl hc _ =>
    have h := hv _ hl
    rw [claim_of_isClosure hc] at h
    have h := h.mono (B' := Effs.all) (o' := true) (fun _ _ => trivial) (fun h => by cases h)
    rw [hk, Ty.ceiling_of_kind hk]
    exact ⟨h, h⟩
  | @held _ c _ _ _ b _ _ hk hl hc hU hR _ =>
    have h := hv _ hl
    have h' := h.underCeiling (k := some c) (fun c' hc' => by cases hc'; exact ⟨hU, hR⟩)
    rw [claim_of_isClosure hc] at h h'
    have hsub : Effs.Sub (b.sem σ) c.allows := (sem_of_outer_nil (outer_of_U_nil hU)).trans hR
    rw [hk, Ty.ceiling_of_kind hk]
    exact ⟨h.mono hsub fun _ => callsOwn_of_U_nil hU, h'.mono hsub fun _ => callsOwn_of_U_nil hU⟩
  | data hk hl _ =>
    have h := hv _ hl
    rw [Kind.claim_data hk, Ty.ceiling_data hk]
    exact ⟨h, h⟩

theorem EnvOk.find {P Φ σ x v} : ∀ {Γ ρ}, EnvOk P Φ Γ ρ σ → NucleScript.lookup ρ x = some v →
    ∃ b, NucleScript.lookup Γ x = some b ∧ ValOk P Φ (b.claim σ) v := by
  intro Γ ρ h hl
  induction ρ generalizing Γ with
  | nil => simp [NucleScript.lookup] at hl
  | cons yw ρ ih =>
    obtain ⟨y, w⟩ := yw
    cases h with
    | cons hw hrest =>
      by_cases hyx : y = x
      · subst hyx
        simp [NucleScript.lookup] at hl
        subst hl
        exact ⟨_, by simp [NucleScript.lookup], hw⟩
      · simp [NucleScript.lookup, hyx] at hl
        obtain ⟨b', hb', hv'⟩ := ih hrest hl
        exact ⟨b', by simp [NucleScript.lookup, hyx, hb'], hv'⟩

/-- What `find` says when the binding is known already. -/
theorem EnvOk.at {P Φ σ Γ ρ x v b} (h : EnvOk P Φ Γ ρ σ) (hv : NucleScript.lookup ρ x = some v)
    (hb : NucleScript.lookup Γ x = some b) : ValOk P Φ (b.claim σ) v := by
  obtain ⟨b', hb', h⟩ := h.find hv
  rw [hb] at hb'
  cases hb'
  exact h

theorem EnvOk.append {P Φ σ Γ₂ ρ₂} (h₂ : EnvOk P Φ Γ₂ ρ₂ σ) :
    ∀ {ρ₁ Γ₁}, EnvOk P Φ Γ₁ ρ₁ σ → EnvOk P Φ (Γ₁ ++ Γ₂) (ρ₁ ++ ρ₂) σ := by
  intro ρ₁
  induction ρ₁ with
  | nil =>
    intro Γ₁ h₁
    cases h₁
    exact h₂
  | cons xv ρ ih =>
    intro Γ₁ h₁
    cases h₁ with
    | cons hw hr => exact EnvOk.cons hw (ih hr)

/-- An environment keeps its meaning under a new `σ` that agrees on every
parameter its bindings use. -/
theorem EnvOk.congr {P Φ σ σ'} : ∀ {ρ Γ}, EnvOk P Φ Γ ρ σ →
    (∀ y b, (y, b) ∈ Γ → ∀ q, q ∈ b.outer → σ' q = σ q) → EnvOk P Φ Γ ρ σ' := by
  intro ρ
  induction ρ with
  | nil =>
    intro Γ h _
    cases h
    exact EnvOk.nil
  | cons xv ρ ih =>
    intro Γ h hσ
    cases h with
    | @cons x b v Γ' _ _ hv hr =>
      refine EnvOk.cons ?_ (ih hr fun y b' hy => hσ y b' (List.mem_cons_of_mem _ hy))
      cases hb : b.isClosure with
      | false =>
        cases b with
        | data k => exact hv
        | known => simp [Binding.isClosure] at hb
        | param => simp [Binding.isClosure] at hb
      | true =>
        rw [claim_of_isClosure hb] at hv ⊢
        refine hv.mono ?_ (fun h => h)
        intro e he
        rcases he with hR | ⟨q, hq, hqe⟩
        · exact Or.inl hR
        · refine Or.inr ⟨q, hq, ?_⟩
          rw [hσ x b (List.mem_cons_self ..) q hq]
          exact hqe

/-- What a value holds keeps the claim of the type it is held under. -/
theorem ValOk.payload {P Φ} {σ σ' : Param → Effs} {b : Binding} {v tag pv} (h : ValOk P Φ (b.claim σ) v) (ht : v.tagOf = some (tag, pv)) :
    ValOk P Φ ((b.payload P tag).claim σ') pv := by
  have hd : ∃ k, b = .data k := by
    cases b with
    | data k => exact ⟨k, rfl⟩
    | known => cases h; simp [Val.tagOf] at ht
    | param => cases h; simp [Val.tagOf] at ht
  obtain ⟨k, rfl⟩ := hd
  simp only [Binding.claim] at h
  cases h with
  | pool => simp [Val.tagOf] at ht
  | base => simp [Val.tagOf] at ht
  | ok hw =>
    simp only [Val.tagOf, Option.some.injEq, Prod.mk.injEq] at ht
    obtain ⟨rfl, rfl⟩ := ht
    exact ofKind_ok hw
  | err hw =>
    simp only [Val.tagOf, Option.some.injEq, Prod.mk.injEq] at ht
    obtain ⟨rfl, rfl⟩ := ht
    exact ofKind_ok hw
  | variant hp hw =>
    simp only [Val.tagOf, Option.some.injEq, Prod.mk.injEq] at ht
    obtain ⟨rfl, rfl⟩ := ht
    simp only [Binding.payload, hp]
    exact ofKind_ok hw

/-- A value made from what fits keeps the claim of its type. -/
theorem evalV_ok {P Φ Γ ρ σ ex v} (henv : EnvOk P Φ Γ ρ σ) (hex : ValueOk P Γ ex) (h : EvalV P ρ ex v) :
    ValOk P Φ (.holds ex.kind) v := by
  cases h with
  | pool => exact ValOk.pool
  | outcomeOk => exact ValOk.ok ValOk.base
  | outcomeErr => exact ValOk.err ValOk.base
  | lit => exact ValOk.base
  | ok hl =>
    cases hex with
    | ok ha => exact ValOk.ok (ha.value fun _ hb => henv.at hl hb).2
  | err hl =>
    cases hex with
    | err ha => exact ValOk.err (ha.value fun _ hb => henv.at hl hb).2
  | variant hp hl =>
    cases hex with
    | variant hp' ha =>
      rw [hp] at hp'
      cases hp'
      exact ValOk.variant hp (ha.value fun _ hb => henv.at hl hb).2
  | empty hp =>
    cases hex with
    | empty hp' hk =>
      rw [hp] at hp'
      cases hp'
      refine ValOk.variant hp ?_
      rw [hk]
      exact ValOk.base

theorem sub_addIf (add : Bool) (A R : Effs) : Effs.Sub R (addIf add A R) := by
  intro e h
  cases add with
  | false => exact h
  | true => exact Or.inr h

/-- Types a run cannot tell apart say the same about closures. -/
theorem Ty.kind_of_agree : ∀ {t u : Ty}, t.agree u = true → t.kind = u.kind
  | .fn k ts r, u, h => by
    cases u with
    | fn k' ts' r' =>
      simp only [Ty.agree, Bool.and_eq_true, decide_eq_true_eq] at h
      simp only [Ty.kind, h.1.1]
    | _ => simp [Ty.agree] at h
  | .pool _, u, h => by cases u <;> first | rfl | simp [Ty.agree] at h
  | .base _, u, h => by cases u <;> first | rfl | simp [Ty.agree] at h
  | .result t e _, u, h => by
    cases u with
    | result t' e' _ =>
      simp only [Ty.agree, Bool.and_eq_true] at h
      simp only [Ty.kind, Ty.kind_of_agree h.1, Ty.kind_of_agree h.2]
    | _ => simp [Ty.agree] at h
  | .enum e _, u, h => by
    cases u with
    | enum e' _ =>
      simp only [Ty.agree, decide_eq_true_eq] at h
      simp only [Ty.kind, h]
    | _ => simp [Ty.agree] at h

mutual
theorem Ty.agree_refl : ∀ t : Ty, t.agree t = true
  | .fn k ts r => by simp only [Ty.agree, decide_true, agrees_refl ts, Ty.agree_refl r, Bool.and_self]
  | .pool (.prof _) => by simp only [Ty.agree, PTy.agree, decide_true]
  | .pool (.var _) => rfl
  | .base _ => by simp only [Ty.agree, decide_true]
  | .result t e _ => by simp only [Ty.agree, Ty.agree_refl t, Ty.agree_refl e, Bool.and_self]
  | .enum _ _ => by simp only [Ty.agree, decide_true]

theorem agrees_refl : ∀ ts : List Ty, agrees ts ts = true
  | [] => rfl
  | t :: ts => by simp only [agrees, Ty.agree_refl t, agrees_refl ts, Bool.and_self]
end

/-- The callee's environment is what its parameters' bindings claim: an
argument to a parameter with a ceiling fits it and takes it on, one that is
no closure holds what the type says, and each parameter without a ceiling
holds a closure doing at most `σ'' p`, which bounds everything the call
passes. -/
theorem bindArgs_ok {P Φ Γ ρ σ σ'' A i} (henv : EnvOk P Φ Γ ρ σ) :
    ∀ {ps as ρf}, BindArgs ρ ps as ρf → (∀ p, p ∈ owns i ps → Effs.Sub A (σ'' p)) →
    ∀ {add ts R U}, ArgsOk Γ add ts as R U → agrees ts (Params.types ps) = true →
    Effs.Sub (Effs.union R (bigU σ U)) A →
    EnvOk P Φ (paramCtx i ps) ρf σ'' := by
  intro ps as ρf hbind
  induction hbind with
  | nil => intro _ _ _ _ _ _ _ _; exact EnvOk.nil
  | @cons p t a ps as v ρf hl hrest ih =>
    intro hps add ts R U ha hts hA
    have hps' : ∀ p', p' ∈ owns i ps → Effs.Sub A (σ'' p') :=
      fun p' h => hps p' (List.mem_cons_of_mem _ h)
    cases ts with
    | nil => simp [Params.types, agrees] at hts
    | cons u ts =>
      simp only [Params.types, List.map_cons, agrees, Bool.and_eq_true] at hts
      have hk := Ty.kind_of_agree hts.1
      have hrec := fun {R U} (h : ArgsOk Γ add ts as R U) => ih hps' h hts.2
      cases ha with
      | @free _ _ _ _ b R U hu hlb hc ht =>
        rw [hu] at hk
        have hv := henv.at hl hlb
        rw [claim_of_isClosure hc] at hv
        refine EnvOk.cons ?_ (hrec ht ?_)
        · simp only [paramBinding, ← hk, Ty.ceiling_of_kind hk.symm]
          refine hv.mono ?_ (fun h => by simp [Binding.callsOwn] at h)
          intro e he
          refine Or.inr ⟨(p, i), param_mem_outer _, hps (p, i) (List.mem_cons_self ..) e (hA e ?_)⟩
          rcases he with hR | hU
          · exact Or.inl (Or.inl hR)
          · exact Or.inr (bigU_append_left σ _ _ e hU)
        · intro e he
          apply hA e
          rcases he with hR | hU
          · exact Or.inl (Or.inr hR)
          · exact Or.inr (bigU_append_right σ _ _ e hU)
      | @held _ c _ _ _ b R U hu hlb hc hU hR ht =>
        have hone := (ArgsOk.held (add := add) hu hlb hc hU hR ArgsOk.nil).value (P := P) (Φ := Φ) (σ := σ)
          (v := v) fun b' hb' => henv.at hl hb'
        rw [hu] at hk hone
        refine EnvOk.cons ?_ (hrec ht ?_)
        · simp only [paramBinding, ← hk, Ty.ceiling_of_kind hk.symm]
          rw [Ty.ceiling_of_kind hu] at hone
          exact ofKind_ok hone.2
        · intro e he
          apply hA e
          rcases he with h₁ | h₂
          · exact Or.inl (sub_addIf _ _ _ e h₁)
          · exact Or.inr h₂
      | data hu hlb ht =>
        rw [hk] at hu hlb
        have hv := henv.at hl hlb
        refine EnvOk.cons ?_ (hrec ht hA)
        have hb : paramBinding i p t = .data t.kind := by
          unfold paramBinding
          cases ht : t.kind with
          | closure => rw [ht] at hu; simp [Kind.isClosure] at hu
          | plain => rfl
          | result => rfl
          | enum => rfl
        rw [hb, Ty.ceiling_data hu]
        exact hv

/-! ## Soundness -/

/-- A value with nothing in it that conforms to a type keeps its claim. -/
theorem ValOk.base_conforms {P Φ b} : ∀ {T : Ty}, Conforms T (.base b) → ValOk P Φ T.kind.claim (.base b)
  | .base _, _ => ValOk.base
  | .fn _ _ _, h => by simp [Conforms] at h
  | .pool p, h => by cases p <;> simp [Conforms] at h
  | .result _ _ _, h => by simp [Conforms] at h
  | .enum _ _, h => by simp [Conforms] at h

/-- What a call gets keeps the claim of the type that is returned. -/
theorem End.value_ok {P Φ} {e : End} {T : Ty} {v : Val} (hv : e.value T = some v) (hc : Conforms T v)
    (hg : ∀ w, e = .gave w → ValOk P Φ T.kind.claim w) : ValOk P Φ T.kind.claim v := by
  cases e with
  | gave w =>
    cases hv
    exact hg _ rfl
  | went =>
    cases hv
    exact ValOk.base_conforms hc
  | failed =>
    cases T with
    | result t e rem =>
      cases hv
      exact ValOk.err (ValOk.base_conforms hc.2)
    | fn => cases hv
    | pool => cases hv
    | base => cases hv
    | enum => cases hv

/-- Bound to a name, a returned value is what its type's binding claims. -/
theorem ValOk.returned {P Φ σ} {T : Ty} {v : Val} (h : ValOk P Φ T.kind.claim v) :
    ValOk P Φ ((ofKind T.kind).claim σ) (v.underCeiling T.ceiling) := by
  cases hk : T.kind.isClosure with
  | false => rw [Ty.ceiling_data hk]; exact ofKind_ok h
  | true =>
    cases hT : T.kind with
    | closure c =>
      rw [hT] at h
      rw [Ty.ceiling_of_kind hT]
      refine (ofKind_ok h).underCeiling ?_
      intro c' hc'
      subst hc'
      exact ⟨rfl, Effs.Sub.refl _⟩
    | _ => rw [hT] at hk; cases hk

/-- What a body gives back keeps the claim of the type it returns. -/
theorem ReturnOk.value {P Φ Γ} {σ : Param → Effs} {T a v} (h : ReturnOk Γ T a)
    (hv : ∀ b, lookup Γ a = some b → ValOk P Φ (b.claim σ) v) : ValOk P Φ T.kind.claim (T.wrap v) := by
  cases h with
  | same h =>
    have h := (h.value hv).1
    cases T with
    | result t e rem =>
      -- A value of a `Result`'s kind is an `Ok` or an `Err` already.
      simp only [Ty.kind, Kind.claim] at h ⊢
      cases h with
      | ok h => exact ValOk.ok h
      | err h => exact ValOk.err h
    | _ => exact h
  | @wrapped t e rem _ _ _ hr h =>
    have ⟨h, h'⟩ := h.value hv
    have hw : (Ty.result t e rem).wrap v = .ok (v.underCeiling t.ceiling) := by
      cases v with
      | ok w => cases hk : t.kind <;> rw [hk] at h hr <;> first | cases hr | skip
                all_goals first | cases h | (rename_i c; cases c <;> cases h)
      | err w => cases hk : t.kind <;> rw [hk] at h hr <;> first | cases hr | skip
                 all_goals first | cases h | (rename_i c; cases c <;> cases h)
      | _ => rfl
    rw [hw]
    exact ValOk.ok h'

/-- What a statement run in a body that returns a `T` has done, and gives
back, is within its rules: every event is within its effects (with the
parameters' closures bounded by `σ`) and allowed by every ceiling in force
that the statement itself did not inherit. -/
def Within (P : Program) (Φ : Name → Effs) (T : Ty) (cs : List Ceiling) (σ : Param → Effs) (R : Effs)
    (U : List Param) (t : List Event) (st : Status) : Prop :=
  (∀ ev, ev ∈ t → (Effs.union R (bigU σ U)) ev.effect ∧ (∀ c, c ∈ ev.ceilings → c ∈ cs ∨ c.allows ev.effect)) ∧
  ∀ v, st = .ended (.gave v) → ValOk P Φ T.kind.claim v

/-- The environment a closure's body runs in is what its rules say it is, where
its own parameters hold what the call passed. -/
theorem closure_env {P Φ Γ ρ σ σc A ts args R U add own i ps r body ρ' ks ρa Γc Rb Ub Rs Us}
    (henv : EnvOk P Φ Γ ρ σ) (hbind : BindArgs ρ ps args ρa) (hargs : ArgsOk Γ add ts args R U)
    (hts : agrees ts ps.types = true) (hA : Effs.Sub (Effs.union R (bigU σ U)) A)
    (hfresh : Fresh (owns i ps) Γc)
    (htb : Typed P Φ r (paramCtx i ps ++ (selfCtx own (.known Rs Us (owns i ps)) ++ Γc)) body Rb Ub)
    (hR : Effs.Sub Rb Rs) (hU : ∀ q, q ∈ Ub → q ∈ Us) (henvc : EnvOk P Φ Γc ρ' σc)
    (hceil : ∀ c, c ∈ ks → (∀ q, q ∈ Us → q ∉ owns i ps) ∧ Effs.Sub (Effs.union Rs (bigU σc Us)) c.allows) :
    ∃ σ'' : Param → Effs, (∀ q, q ∈ owns i ps → σ'' q = A) ∧ (∀ q, q ∉ owns i ps → σ'' q = σc q) ∧
      EnvOk P Φ (paramCtx i ps ++ (selfCtx own (.known Rs Us (owns i ps)) ++ Γc))
        (ρa ++ (selfEnv own (.closure own ps r body ρ' ks) ++ ρ')) σ'' := by
  -- The closure's own parameters hold the arguments; everything it captured
  -- keeps its meaning, since nothing in it uses a parameter with their number.
  obtain ⟨σ'', hin, hout⟩ : ∃ σ'' : Param → Effs,
      (∀ q, q ∈ owns i ps → σ'' q = A) ∧ (∀ q, q ∉ owns i ps → σ'' q = σc q) :=
    ⟨fun q => if q ∈ owns i ps then A else σc q, fun q h => by simp [h], fun q h => by simp [h]⟩
  refine ⟨σ'', hin, hout, ?_⟩
  have henva : EnvOk P Φ (paramCtx i ps) ρa σ'' := by
    refine bindArgs_ok henv hbind ?_ hargs hts hA
    intro p hp
    rw [hin p hp]
    exact Effs.Sub.refl _
  refine EnvOk.append (EnvOk.append (henvc.congr fun y b' hyb q hq => hout q (hfresh y b' hyb q hq)) ?_) henva
  -- Its own name, if it has one, holds the closure itself.
  cases own with
  | none => exact EnvOk.nil
  | some x =>
    refine EnvOk.cons ?_ EnvOk.nil
    refine ValOk.closure hfresh htb hR hU henvc ?_ (fun h => callsOwn_false h) hceil
    intro e he
    rcases he with h₁ | ⟨q, hq, hqe⟩
    · exact Or.inl h₁
    · refine Or.inr ⟨q, hq, ?_⟩
      rw [hout q (mem_outerOf.mp hq).2]
      exact hqe

/-- What a call to a closure does, given what its body did in the environment
above, is within what the rules add for the call; and what is given back
keeps the claim of the type the closure returns. -/
theorem closure_call {P Φ Γ ρ σ cs x bx args ts R U own ps r body ρ' ks ρa t st}
    (henv : EnvOk P Φ Γ ρ σ) (hl : lookup ρ x = some (.closure own ps r body ρ' ks))
    (hlb : lookup Γ x = some bx) (hbind : BindArgs ρ ps args ρa) (hargs : ArgsOk Γ bx.addsAll ts args R U)
    (hts : agrees ts ps.types = true)
    (ih : ∀ {Γ' R' U' σ'}, Typed P Φ r Γ' body R' U' →
      EnvOk P Φ Γ' (ρa ++ (selfEnv own (.closure own ps r body ρ' ks) ++ ρ')) σ' →
      Within P Φ r (ks ++ cs) σ' R' U' t st) :
    Within P Φ r cs σ (Effs.union bx.R (argEffs bx R)) (bx.outer ++ argUses bx U) t st := by
  have hv := henv.at hl hlb
  have hcl : bx.isClosure = true := by
    cases bx with
    | known => rfl
    | param => rfl
    | data k => cases hv
  rw [claim_of_isClosure hcl] at hv
  cases hv with
  | @closure _ _ Γc σc _ i _ _ _ _ _ Rb Ub Rs Us hfresh htb hR hU henvc hbound hown hceil =>
    obtain ⟨σ'', hin, hout, henv''⟩ :=
      closure_env henv hbind hargs hts (Effs.Sub.refl _) hfresh htb hR hU henvc hceil
    obtain ⟨hevs, hgave⟩ := ih htb henv''
    refine ⟨fun ev hev => ?_, hgave⟩
    obtain ⟨he, hc⟩ := hevs ev hev
    have he : Effs.union Rs (bigU σ'' Us) ev.effect := by
      rcases he with h₁ | h₂
      · exact Or.inl (hR _ h₁)
      · exact Or.inr (bigU_mono hU _ h₂)
    have lift : ∀ e, Effs.union Rs (bigU σc (outerOf Us (owns i ps))) e →
        Effs.union (Effs.union bx.R (argEffs bx R)) (bigU σ (bx.outer ++ argUses bx U)) e := by
      intro e h'
      rcases hbound e h' with hR | hU
      · exact Or.inl (Or.inl hR)
      · exact Or.inr (bigU_append_left σ _ _ e hU)
    refine ⟨?_, ?_⟩
    · rcases he with hR | ⟨q, hq, hqe⟩
      · exact lift _ (Or.inl hR)
      · by_cases hqp : q ∈ owns i ps
        · -- A use of its own parameter: the callee may call its arguments, so
          -- the call counts them.
          cases hm : bx.mayCallArgs with
          | false =>
            have hco : bx.callsOwn = false := by
              cases bx with
              | known R' U' ps' =>
                simp only [Binding.mayCallArgs, Bool.not_eq_false', List.isEmpty_iff] at hm
                subst hm
                simp [Binding.callsOwn]
              | param p => simp [Binding.mayCallArgs] at hm
              | data k => rfl
            exact absurd hqp (hown hco q hq)
          | true =>
            rw [hin q hqp] at hqe
            rcases hqe with hR | hU
            · exact Or.inl (Or.inr (by simp [argEffs, hm]; exact hR))
            · exact Or.inr (bigU_append_right σ _ _ _ (by simp only [argUses, hm, ite_true]; exact hU))
        · rw [hout q hqp] at hqe
          exact lift _ (Or.inr ⟨q, mem_outerOf.mpr ⟨hq, hqp⟩, hqe⟩)
    · intro c hcin
      rcases hc c hcin with hks | hall
      · rcases List.mem_append.mp hks with hk | hcs
        · obtain ⟨hno, hsub⟩ := hceil c hk
          refine Or.inr (hsub _ ?_)
          rcases he with hR | ⟨q, hq, hqe⟩
          · exact Or.inl hR
          · rw [hout q (hno q hq)] at hqe
            exact Or.inr ⟨q, hq, hqe⟩
        · exact Or.inl hcs
      · exact Or.inr hall

/-- The same for a function. -/
theorem fun_call {P Φ Γ ρ σ cs f d args R U ρf t st} (hP : ProgramOk P Φ)
    (henv : EnvOk P Φ Γ ρ σ) (hf : P.fns f = some d) (hbind : BindArgs ρ d.params args ρf)
    (hargs : ArgsOk Γ false d.params.types args R U)
    (ih : ∀ {Γ' R' U' σ'}, Typed P Φ d.ret Γ' d.body R' U' → EnvOk P Φ Γ' ρf σ' →
      Within P Φ d.ret cs σ' R' U' t st) :
    Within P Φ d.ret cs σ (Effs.union (Φ f) R) U t st := by
  obtain ⟨Rb, Ub, htb, hsig⟩ := hP f d hf
  have henvf := bindArgs_ok (i := 0) (σ'' := fun _ => Effs.union R (bigU σ U)) henv hbind
    (fun _ _ => Effs.Sub.refl _) hargs (agrees_refl _) (Effs.Sub.refl _)
  obtain ⟨hevs, hgave⟩ := ih htb henvf
  refine ⟨fun ev hev => ?_, hgave⟩
  obtain ⟨he, hc⟩ := hevs ev hev
  refine ⟨?_, hc⟩
  rcases he with hR | hU
  · exact Or.inl (Or.inl (hsig _ hR))
  · rcases bigU_const _ Ub _ hU with hR' | hU'
    · exact Or.inl (Or.inr hR')
    · exact Or.inr hU'

/-- Whatever a statement has done, whether or not its run ended, is within
its rules. -/
theorem run_sound {P Φ} (hP : ProgramOk P Φ) :
    ∀ {ρ cs s n t st}, Run P ρ cs s n t st →
    ∀ {T Γ R U σ}, Typed P Φ T Γ s R U → EnvOk P Φ Γ ρ σ → Within P Φ T cs σ R U t st := by
  intro ρ cs s n t st h
  -- One of two statements ran: what it did is within what both may do.
  have left : ∀ {T cs σ R₁ R₂ U₁ U₂ t st}, Within P Φ T cs σ R₁ U₁ t st →
      Within P Φ T cs σ (Effs.union R₁ R₂) (U₁ ++ U₂) t st := by
    intro T cs σ R₁ R₂ U₁ U₂ t st h
    refine ⟨fun ev hev => ⟨?_, (h.1 ev hev).2⟩, h.2⟩
    rcases (h.1 ev hev).1 with hR | hU
    · exact Or.inl (Or.inl hR)
    · exact Or.inr (bigU_append_left σ _ _ _ hU)
  have right : ∀ {T cs σ R₁ R₂ U₁ U₂ t st}, Within P Φ T cs σ R₂ U₂ t st →
      Within P Φ T cs σ (Effs.union R₁ R₂) (U₁ ++ U₂) t st := by
    intro T cs σ R₁ R₂ U₁ U₂ t st h
    refine ⟨fun ev hev => ⟨?_, (h.1 ev hev).2⟩, h.2⟩
    rcases (h.1 ev hev).1 with hR | hU
    · exact Or.inl (Or.inr hR)
    · exact Or.inr (bigU_append_right σ _ _ _ hU)
  -- Both ran, one after the other.
  have both : ∀ {T T' cs σ R U t₁ t₂ st st'}, Within P Φ T' cs σ R U t₁ st' → Within P Φ T cs σ R U t₂ st →
      Within P Φ T cs σ R U (t₁ ++ t₂) st := fun h₁ h₂ =>
    ⟨fun ev hev => (List.mem_append.mp hev).elim (h₁.1 ev) (h₂.1 ev), h₂.2⟩
  -- Nothing was done and nothing given back.
  have idle : ∀ {T cs σ R U st}, (∀ v, st ≠ .ended (.gave v)) → Within P Φ T cs σ R U [] st :=
    fun hne => ⟨fun _ hev => (by cases hev), fun v hv => absurd hv (hne v)⟩
  -- What the caller of a body that ended without giving it a value has.
  have over : ∀ {T T' cs σ R U t st st'}, Within P Φ T' cs σ R U t st' → (∀ v, st ≠ .ended (.gave v)) →
      Within P Φ T cs σ R U t st := fun h hne => ⟨h.1, fun v hv => absurd hv (hne v)⟩
  induction h with
  | cut => intro _ _ _ _ _ _ _; exact idle fun _ h => by cases h
  | opNothing => intro _ _ _ _ _ _ _; exact idle fun _ h => by cases h
  | fail => intro _ _ _ _ _ _ _; exact idle fun _ h => by cases h
  | loopDone => intro _ _ _ _ _ _ _; exact idle fun _ h => by cases h
  | tryErr _ => intro _ _ _ _ _ _ _; exact idle fun _ h => by cases h
  | opEffect he =>
    intro T Γ R U σ ht _
    cases ht
    refine ⟨fun ev hev => ?_, fun _ h => by cases h⟩
    rw [List.mem_singleton] at hev
    subst hev
    exact ⟨Or.inl he, fun c hc => Or.inl hc⟩
  | ret hl =>
    intro T Γ R U σ ht henv
    cases ht with
    | ret hr =>
      refine ⟨fun _ hev => (by cases hev), fun v hv => ?_⟩
      cases hv
      exact hr.value fun _ hb => henv.at hl hb
  | seq _ _ ih₁ ih₂ =>
    intro T Γ R U σ ht henv
    cases ht with
    | seq h₁ h₂ => exact both (left (ih₁ h₁ henv)) (right (ih₂ h₂ henv))
  | seqStop _ _ ih =>
    intro T Γ R U σ ht henv
    cases ht with
    | seq h₁ _ => exact left (ih h₁ henv)
  | choiceLeft _ ih =>
    intro T Γ R U σ ht henv
    cases ht with
    | choice h₁ _ => exact left (ih h₁ henv)
  | choiceRight _ ih =>
    intro T Γ R U σ ht henv
    cases ht with
    | choice _ h₂ => exact right (ih h₂ henv)
  | loopStep _ _ ih₁ ih₂ =>
    intro T Γ R U σ ht henv
    cases ht with
    | loop hb => exact both (ih₁ hb henv) (ih₂ (.loop hb) henv)
  | loopStop _ _ ih =>
    intro T Γ R U σ ht henv
    cases ht with
    | loop hb => exact ih hb henv
  | letClosure _ ih =>
    intro T Γ R U σ ht henv
    cases ht with
    | letClosure hf hb hR hU hfit hr =>
      refine ih hr (EnvOk.cons ?_ henv)
      refine ValOk.closure hf hb hR hU henv (Effs.Sub.refl _) (fun h => callsOwn_false h) ?_
      intro c hc
      obtain ⟨hU, hR⟩ := hfit c (mem_toList hc)
      exact ⟨fun q hq => (by rw [hU] at hq; cases hq), fits_sem hU hR⟩
  | letAlias hl _ ih =>
    intro T Γ R U σ ht henv
    cases ht with
    | letAlias hlb hfit hr => exact ih hr (EnvOk.cons ((henv.at hl hlb).underCeiling hfit) henv)
  | callClosure hl hts hr _ hbind _ hv hc _ ih₁ ih₂ =>
    intro T Γ R U σ ht henv
    cases ht with
    | callClosure hlb hargs hrest =>
      have hcall := closure_call henv hl hlb hbind hargs hts ih₁
      have hval := End.value_ok (P := P) (Φ := Φ) hv hc fun w hw => hcall.2 w (by rw [hw])
      rw [← Ty.kind_of_agree hr] at hval
      exact both (left hcall) (right (ih₂ hrest (EnvOk.cons hval.returned henv)))
  | callClosureFails hl hts _ _ hbind _ _ ih =>
    intro T Γ R U σ ht henv
    cases ht with
    | callClosure hlb hargs _ => exact over (left (closure_call henv hl hlb hbind hargs hts ih)) fun _ h => by cases h
  | callClosureCut hl hts _ _ hbind _ _ ih =>
    intro T Γ R U σ ht henv
    cases ht with
    | callClosure hlb hargs _ => exact over (left (closure_call henv hl hlb hbind hargs hts ih)) fun _ h => by cases h
  | callFun hf _ hbind _ hv hc _ ih₁ ih₂ =>
    intro T Γ R U σ ht henv
    cases ht with
    | callFun hf' hargs hrest =>
      rw [hf] at hf'
      cases hf'
      have hcall := fun_call hP henv hf hbind hargs ih₁
      have hval := End.value_ok (P := P) (Φ := Φ) hv hc fun w hw => hcall.2 w (by rw [hw])
      exact both (left hcall) (right (ih₂ hrest (EnvOk.cons hval.returned henv)))
  | callFunFails hf _ hbind _ _ ih =>
    intro T Γ R U σ ht henv
    cases ht with
    | callFun hf' hargs _ =>
      rw [hf] at hf'
      cases hf'
      exact over (left (fun_call hP henv hf hbind hargs ih)) fun _ h => by cases h
  | callFunCut hf _ hbind _ _ ih =>
    intro T Γ R U σ ht henv
    cases ht with
    | callFun hf' hargs _ =>
      rw [hf] at hf'
      cases hf'
      exact over (left (fun_call hP henv hf hbind hargs ih)) fun _ h => by cases h
  | letVal hv _ ih =>
    intro T Γ R U σ ht henv
    cases ht with
    | letVal hex hr => exact ih hr (EnvOk.cons (evalV_ok henv hex hv) henv)
  | tryOk hl _ _ ih =>
    intro T Γ R U σ ht henv
    cases ht with
    | tryOk hlb hfit hr =>
      have hv := (henv.at hl hlb).payload (σ' := σ) (tag := "Ok") rfl
      exact ih hr (EnvOk.cons (hv.underCeiling hfit) henv)
  | matchThen hl htag _ ih =>
    intro T Γ R U σ ht henv
    cases ht with
    | matchTag hlb h₁ _ => exact left (ih h₁ (EnvOk.cons ((henv.at hl hlb).payload htag) henv))
  | matchElse hl _ _ _ ih =>
    intro T Γ R U σ ht henv
    cases ht with
    | matchTag hlb _ h₂ => exact right (ih h₂ (EnvOk.cons (henv.at hl hlb) henv))

/-! ## For a whole program

The theorems hold of a program's `Run`s, ended or cut, and so of its `Eval`s
(`Eval.run`). -/

/-- A whole program, a statement run from nothing under no ceilings, has at
any point performed only effects its rules report. -/
theorem program_effects_sound {P Φ T s n t st R U} (hP : ProgramOk P Φ)
    (h : Run P [] [] s n t st) (ht : Typed P Φ T [] s R U) :
    ∀ ev, ev ∈ t → R ev.effect := by
  intro ev hev
  rcases ((run_sound hP h ht (EnvOk.nil (σ := fun _ => Effs.none))).1 ev hev).1 with hR | hU
  · exact hR
  · obtain ⟨_, _, hn⟩ := hU
    exact False.elim hn

/-- Every operation a whole program has performed at any point is allowed by
every ceiling of the closure calls it ran inside. -/
theorem program_ceilings_sound {P Φ T s n t st R U} (hP : ProgramOk P Φ)
    (h : Run P [] [] s n t st) (ht : Typed P Φ T [] s R U) :
    ∀ ev, ev ∈ t → ∀ c, c ∈ ev.ceilings → c.allows ev.effect := by
  intro ev hev c hc
  rcases ((run_sound hP h ht (EnvOk.nil (σ := fun _ => Effs.none))).1 ev hev).2 c hc with hnil | hall
  · cases hnil
  · exact hall

/-! ## Confirmation -/

/-- Every operation in a statement, closure bodies included, carries the
confirmation it needs: the checker's rule for each operation. -/
inductive Confirmed : Stmt → Prop
  | op {o} : o.confirmed = true → Confirmed (.op o)
  | seq {s₁ s₂} : Confirmed s₁ → Confirmed s₂ → Confirmed (.seq s₁ s₂)
  | choice {s₁ s₂} : Confirmed s₁ → Confirmed s₂ → Confirmed (.choice s₁ s₂)
  | letClosure {x k ps r body rest} : Confirmed body → Confirmed rest →
      Confirmed (.letClosure x k ps r body rest)
  | letAlias {x k y rest} : Confirmed rest → Confirmed (.letAlias x k y rest)
  | callClosure {x g args ts r rest} : Confirmed rest → Confirmed (.callClosure x g args ts r rest)
  | callFun {x f args inst rest} : Confirmed rest → Confirmed (.callFun x f args inst rest)
  | ret {T a} : Confirmed (.ret T a)
  | loop {body} : Confirmed body → Confirmed (.loop body)
  | letVal {x ex rest} : Confirmed rest → Confirmed (.letVal x ex rest)
  | tryOk {x ty y rest} : Confirmed rest → Confirmed (.tryOk x ty y rest)
  | matchTag {y tag z s₁ s₂} : Confirmed s₁ → Confirmed s₂ → Confirmed (.matchTag y tag z s₁ s₂)
  | noMatch {y} : Confirmed (.noMatch y)

mutual
inductive ValConfirmed : Val → Prop
  | closure {own ps r body env ks} : Confirmed body → EnvConfirmed env →
      ValConfirmed (.closure own ps r body env ks)
  | pool {p} : ValConfirmed (.pool p)
  | base {b} : ValConfirmed (.base b)
  | ok {v} : ValConfirmed v → ValConfirmed (.ok v)
  | err {v} : ValConfirmed v → ValConfirmed (.err v)
  | variant {e tag v} : ValConfirmed v → ValConfirmed (.variant e tag v)

inductive EnvConfirmed : Env → Prop
  | nil : EnvConfirmed []
  | cons {x v ρ} : ValConfirmed v → EnvConfirmed ρ → EnvConfirmed ((x, v) :: ρ)
end

theorem EnvConfirmed.find {x v} : ∀ {ρ}, EnvConfirmed ρ → NucleScript.lookup ρ x = some v →
    ValConfirmed v := by
  intro ρ h hl
  induction ρ with
  | nil => simp [NucleScript.lookup] at hl
  | cons yw ρ ih =>
    obtain ⟨y, w⟩ := yw
    cases h with
    | cons hw hrest =>
      by_cases hyx : y = x
      · subst hyx
        simp [NucleScript.lookup] at hl
        subst hl
        exact hw
      · simp [NucleScript.lookup, hyx] at hl
        exact ih hrest hl

theorem EnvConfirmed.append {ρ₂} (h₂ : EnvConfirmed ρ₂) :
    ∀ {ρ₁}, EnvConfirmed ρ₁ → EnvConfirmed (ρ₁ ++ ρ₂) := by
  intro ρ₁
  induction ρ₁ with
  | nil => intro _; exact h₂
  | cons xv ρ ih =>
    intro h₁
    cases h₁ with
    | cons hv hr => exact EnvConfirmed.cons hv (ih hr)

theorem ValConfirmed.underCeiling {v} (h : ValConfirmed v) (k : Option Ceiling) :
    ValConfirmed (v.underCeiling k) := by
  cases k with
  | none => exact h
  | some c =>
    cases h with
    | closure hb he => exact ValConfirmed.closure hb he
    | pool => exact ValConfirmed.pool
    | base => exact ValConfirmed.base
    | ok hv => exact ValConfirmed.ok hv
    | err hv => exact ValConfirmed.err hv
    | variant hv => exact ValConfirmed.variant hv

theorem ValConfirmed.payload {v tag pv} (h : ValConfirmed v) (ht : v.tagOf = some (tag, pv)) :
    ValConfirmed pv := by
  cases v with
  | closure => simp [Val.tagOf] at ht
  | pool => simp [Val.tagOf] at ht
  | base => simp [Val.tagOf] at ht
  | ok w =>
    simp only [Val.tagOf, Option.some.injEq, Prod.mk.injEq] at ht
    obtain ⟨_, rfl⟩ := ht
    cases h with
    | ok hw => exact hw
  | err w =>
    simp only [Val.tagOf, Option.some.injEq, Prod.mk.injEq] at ht
    obtain ⟨_, rfl⟩ := ht
    cases h with
    | err hw => exact hw
  | variant e tag' w =>
    simp only [Val.tagOf, Option.some.injEq, Prod.mk.injEq] at ht
    obtain ⟨_, rfl⟩ := ht
    cases h with
    | variant hw => exact hw

theorem evalV_confirmed {P ρ ex v} (hρ : EnvConfirmed ρ) (h : EvalV P ρ ex v) : ValConfirmed v := by
  cases h with
  | pool => exact ValConfirmed.pool
  | outcomeOk => exact ValConfirmed.ok ValConfirmed.base
  | outcomeErr => exact ValConfirmed.err ValConfirmed.base
  | lit => exact ValConfirmed.base
  | ok hl => exact ValConfirmed.ok ((hρ.find hl).underCeiling _)
  | err hl => exact ValConfirmed.err ((hρ.find hl).underCeiling _)
  | variant _ hl => exact ValConfirmed.variant ((hρ.find hl).underCeiling _)
  | empty => exact ValConfirmed.variant ValConfirmed.base

theorem bindArgs_confirmed {ρ} (h : EnvConfirmed ρ) :
    ∀ {ps as ρf}, BindArgs ρ ps as ρf → EnvConfirmed ρf := by
  intro ps as ρf hb
  induction hb with
  | nil => exact EnvConfirmed.nil
  | cons hl _ ih => exact EnvConfirmed.cons ((h.find hl).underCeiling _) ih

def ProgramConfirmed (P : Program) : Prop := ∀ f d, P.fns f = some d → Confirmed d.body

/-- What a call gets from a body that gave back nothing unconfirmed. -/
theorem End.value_confirmed {e : End} {T : Ty} {v : Val} (hv : e.value T = some v)
    (hg : ∀ w, e = .gave w → ValConfirmed w) : ValConfirmed v := by
  cases e with
  | gave w => cases hv; exact hg _ rfl
  | went => cases hv; exact ValConfirmed.base
  | failed => cases T <;> cases hv; exact ValConfirmed.err ValConfirmed.base

theorem ValConfirmed.wrap {v} (h : ValConfirmed v) (T : Ty) : ValConfirmed (T.wrap v) := by
  cases T with
  | result => cases v <;> first | exact h | exact ValConfirmed.ok (h.underCeiling _)
  | _ => exact h

theorem closureEnv_confirmed {ρ ρa ρ' x own ps r body ks} (hρ : EnvConfirmed ρ)
    (hl : lookup ρ x = some (.closure own ps r body ρ' ks)) (ha : EnvConfirmed ρa) :
    Confirmed body ∧ EnvConfirmed (ρa ++ (selfEnv own (.closure own ps r body ρ' ks) ++ ρ')) := by
  have hv := hρ.find hl
  cases hv with
  | closure hb he =>
    refine ⟨hb, EnvConfirmed.append (EnvConfirmed.append he ?_) ha⟩
    cases own with
    | none => exact EnvConfirmed.nil
    | some x => exact EnvConfirmed.cons (hρ.find hl) EnvConfirmed.nil

/-- Every operation a statement performed carried its confirmation, and so
does every one in a closure it gives back. -/
theorem run_confirmed {P} (hP : ProgramConfirmed P) :
    ∀ {ρ cs s n t st}, Run P ρ cs s n t st → Confirmed s → EnvConfirmed ρ →
    (∀ ev, ev ∈ t → ev.confirmed = true) ∧ ∀ v, st = .ended (.gave v) → ValConfirmed v := by
  intro ρ cs s n t st h
  have idle : ∀ {st : Status}, (∀ v, st ≠ .ended (.gave v)) →
      (∀ ev : Event, ev ∈ [] → ev.confirmed = true) ∧ ∀ v, st = .ended (.gave v) → ValConfirmed v :=
    fun hne => ⟨fun _ hev => (by cases hev), fun v hv => absurd hv (hne v)⟩
  have both : ∀ {t₁ t₂ : List Event} {Q : Prop}, (∀ ev, ev ∈ t₁ → ev.confirmed = true) →
      (∀ ev, ev ∈ t₂ → ev.confirmed = true) ∧ Q → (∀ ev, ev ∈ t₁ ++ t₂ → ev.confirmed = true) ∧ Q :=
    fun h₁ h₂ => ⟨fun ev hev => (List.mem_append.mp hev).elim (h₁ ev) (h₂.1 ev), h₂.2⟩
  induction h with
  | cut => intro _ _; exact idle fun _ h => by cases h
  | opNothing => intro _ _; exact idle fun _ h => by cases h
  | fail => intro _ _; exact idle fun _ h => by cases h
  | loopDone => intro _ _; exact idle fun _ h => by cases h
  | tryErr _ => intro _ _; exact idle fun _ h => by cases h
  | opEffect _ =>
    intro hc _
    refine ⟨fun ev hev => ?_, fun _ h => by cases h⟩
    rw [List.mem_singleton] at hev
    subst hev
    cases hc with
    | op h => exact h
  | ret hl =>
    intro _ henv
    refine ⟨fun _ hev => (by cases hev), fun v hv => ?_⟩
    cases hv
    exact (henv.find hl).wrap _
  | seq _ _ ih₁ ih₂ =>
    intro hc henv
    cases hc with
    | seq h₁ h₂ => exact both (ih₁ h₁ henv).1 (ih₂ h₂ henv)
  | seqStop _ _ ih => intro hc henv; cases hc with | seq h₁ _ => exact ih h₁ henv
  | choiceLeft _ ih => intro hc henv; cases hc with | choice h₁ _ => exact ih h₁ henv
  | choiceRight _ ih => intro hc henv; cases hc with | choice _ h₂ => exact ih h₂ henv
  | loopStep _ _ ih₁ ih₂ =>
    intro hc henv
    cases hc with
    | loop hb => exact both (ih₁ hb henv).1 (ih₂ (.loop hb) henv)
  | loopStop _ _ ih => intro hc henv; cases hc with | loop hb => exact ih hb henv
  | letClosure _ ih =>
    intro hc henv
    cases hc with
    | letClosure hb hr => exact ih hr (EnvConfirmed.cons (ValConfirmed.closure hb henv) henv)
  | letAlias hl _ ih =>
    intro hc henv
    cases hc with
    | letAlias hr => exact ih hr (EnvConfirmed.cons ((henv.find hl).underCeiling _) henv)
  | callClosure hl _ _ _ hbind _ hv _ _ ih₁ ih₂ =>
    intro hc henv
    cases hc with
    | callClosure hr =>
      obtain ⟨hb, he⟩ := closureEnv_confirmed henv hl (bindArgs_confirmed henv hbind)
      have h₁ := ih₁ hb he
      have hv := End.value_confirmed hv fun w hw => h₁.2 w (by rw [hw])
      exact both h₁.1 (ih₂ hr (EnvConfirmed.cons (hv.underCeiling _) henv))
  | callClosureFails hl _ _ _ hbind _ _ ih =>
    intro _ henv
    obtain ⟨hb, he⟩ := closureEnv_confirmed henv hl (bindArgs_confirmed henv hbind)
    exact ⟨(ih hb he).1, fun _ h => by cases h⟩
  | callClosureCut hl _ _ _ hbind _ _ ih =>
    intro _ henv
    obtain ⟨hb, he⟩ := closureEnv_confirmed henv hl (bindArgs_confirmed henv hbind)
    exact ⟨(ih hb he).1, fun _ h => by cases h⟩
  | callFun hf _ hbind _ hv _ _ ih₁ ih₂ =>
    intro hc henv
    cases hc with
    | callFun hr =>
      have h₁ := ih₁ (hP _ _ hf) (bindArgs_confirmed henv hbind)
      have hv := End.value_confirmed hv fun w hw => h₁.2 w (by rw [hw])
      exact both h₁.1 (ih₂ hr (EnvConfirmed.cons (hv.underCeiling _) henv))
  | callFunFails hf _ hbind _ _ ih =>
    intro _ henv
    exact ⟨(ih (hP _ _ hf) (bindArgs_confirmed henv hbind)).1, fun _ h => by cases h⟩
  | callFunCut hf _ hbind _ _ ih =>
    intro _ henv
    exact ⟨(ih (hP _ _ hf) (bindArgs_confirmed henv hbind)).1, fun _ h => by cases h⟩
  | letVal hv _ ih =>
    intro hc henv
    cases hc with
    | letVal hr => exact ih hr (EnvConfirmed.cons (evalV_confirmed henv hv) henv)
  | tryOk hl _ _ ih =>
    intro hc henv
    cases hc with
    | tryOk hr =>
      have hv := henv.find hl
      cases hv with
      | ok hw => exact ih hr (EnvConfirmed.cons (hw.underCeiling _) henv)
  | matchThen hl htag _ ih =>
    intro hc henv
    cases hc with
    | matchTag h₁ _ => exact ih h₁ (EnvConfirmed.cons ((henv.find hl).payload htag) henv)
  | matchElse hl _ _ _ ih =>
    intro hc henv
    cases hc with
    | matchTag _ h₂ => exact ih h₂ (EnvConfirmed.cons (henv.find hl) henv)

/-- A whole program whose operations and function bodies all carry their
confirmations has at any point performed only confirmed operations. -/
theorem program_confirmed {P s n t st} (hP : ProgramConfirmed P) (h : Run P [] [] s n t st)
    (hc : Confirmed s) : ∀ ev, ev ∈ t → ev.confirmed = true :=
  (run_confirmed hP h hc EnvConfirmed.nil).1

/-! ## Value shapes

A program is shaped when every call passes its closure or function values
of the types its parameters want, every `let` binds a value of the type its
name gets, every function and closure ends by giving back a value of the type
it returns, `?` meets only a `Result`, and a `match` meets only an enum or a
`Result`, with an arm for every variant it may be. Run where every name
holds a value of its type, a shaped program never reaches a call it cannot
make, a declared type its value does not conform to, a `?` on anything but
a `Result`, or a `match` no arm of which fits: the fourth promise, for the
core. A generic function is checked once, with its type parameters
abstract, and the proof covers every profile a call gives them. -/

/-- Each name's type. -/
abbrev Shapes := List (Name × Ty)

/-- The profiles a call gives a generic function's type parameters. -/
def instFun (inst : List (Name × PTy)) : Name → PTy := fun v => (lookup inst v).getD (.var v)

/-- A value of type `t` may stand where `t'` is wanted: the same type, or
an enum or `Result` known to be one of fewer variants. A closure's own
ceiling is left to the effect rules, which know what it does. -/
inductive TyFits : Ty → Ty → Prop
  | refl {t} : TyFits t t
  | fn {k k' ts r} : TyFits (.fn k ts r) (.fn k' ts r)
  | enum {e r r'} : (∀ x, x ∈ r → x ∈ r') → TyFits (.enum e r) (.enum e r')
  | result {t t' e e' r r'} : TyFits t t' → TyFits e e' → (∀ x, x ∈ r → x ∈ r') →
      TyFits (.result t e r) (.result t' e' r')

/-- The type of a value a `let` binds. -/
inductive ValueShaped (P : Program) (Δ : Shapes) : VExpr → Ty → Prop
  | pool {p} : ValueShaped P Δ (.pool p) (.pool (.prof p))
  | outcome {b} : ValueShaped P Δ (.outcome b) (Ty.res (.base b) (.base "Str"))
  | lit {b} : ValueShaped P Δ (.lit b) (.base b)
  | ok {t e a t'} : lookup Δ a = some t' → TyFits t' t → ValueShaped P Δ (.ok t e a) (Ty.res t e)
  | err {t e a t'} : lookup Δ a = some t' → TyFits t' e → ValueShaped P Δ (.err t e a) (Ty.res t e)
  | variant {e tag a vs t t'} : P.enums e = some vs → P.payload e tag = some t →
      lookup Δ a = some t' → TyFits t' t →
      ValueShaped P Δ (.variant e tag (some a)) (.enum e (vs.map Prod.fst))
  | empty {e tag vs} : P.enums e = some vs → P.payload e tag = some (.base "Void") →
      ValueShaped P Δ (.variant e tag none) (.enum e (vs.map Prod.fst))

/-- What an arm for `tag` binds, for a value of type `t`. -/
def armType (P : Program) : Ty → Name → Option Ty
  | .enum e rem, tag => if tag ∈ rem then P.payload e tag else none
  | .result t e rem, tag =>
    if tag ∈ rem then (if tag = "Ok" then some t else if tag = "Err" then some e else none) else none
  | _, _ => none

/-- A value of type `t` known not to be variant `tag`. -/
def Ty.without (tag : Name) : Ty → Ty
  | .enum e rem => .enum e (rem.filter fun x => x ≠ tag)
  | .result t e rem => .result t e (rem.filter fun x => x ≠ tag)
  | t => t

/-- No variant is left for a value of type `t` to be. -/
def Ty.exhausted : Ty → Prop
  | .enum _ rem => rem = []
  | .result _ _ rem => rem = []
  | _ => False

/-- The values a call passes have the types its callee wants. -/
inductive ArgsShaped (Δ : Shapes) : List Ty → List Name → Prop
  | nil : ArgsShaped Δ [] []
  | cons {t ts a as t'} : lookup Δ a = some t' → TyFits t' t → ArgsShaped Δ ts as →
      ArgsShaped Δ (t :: ts) (a :: as)

/-- What a closure's own name adds to the types in sight of its body. -/
def selfShapes : Option Name → Ty → Shapes
  | none, _ => []
  | some x, t => [(x, t)]

/-- What a body gives back may stand for what it is declared to return, or for
what that `Result`'s `Ok` holds. -/
inductive ReturnShaped : Ty → Ty → Prop
  | same {t T} : TyFits t T → ReturnShaped t T
  | wrapped {t' t e rem} : t'.kind.isResult = false → "Ok" ∈ rem → TyFits t' t →
      ReturnShaped t' (.result t e rem)

/-- Whether a body ends by giving something back, unless it fails. -/
def Stmt.gives : Stmt → Bool
  | .ret _ _ => true
  | .seq _ s₂ => s₂.gives
  | .choice s₁ s₂ => s₁.gives && s₂.gives
  | .letClosure _ _ _ _ _ rest => rest.gives
  | .letAlias _ _ _ rest => rest.gives
  | .callClosure _ _ _ _ _ rest => rest.gives
  | .callFun _ _ _ _ rest => rest.gives
  | .letVal _ _ rest => rest.gives
  | .tryOk _ _ _ rest => rest.gives
  | .matchTag _ _ _ s₁ s₂ => s₁.gives && s₂.gives
  | _ => false

/-- A body that returns a `T` gives something back, unless `T` is `Void`; and
the `Err` of a `Result` it returns is a `Str`, which is what a failure
leaves. -/
def Ends (T : Ty) (body : Stmt) : Prop :=
  (T = .void ∨ body.gives = true) ∧ ∀ t e rem, T = .result t e rem → e = .base "Str" ∧ "Err" ∈ rem

/-- `Shaped P T Δ s`: in `s`, in a body that returns a `T`, every call passes
values of the types its callee wants, every `let` gives its name the type of
its value, and every `?` and `match` meets a value it can take. -/
inductive Shaped (P : Program) : Ty → Shapes → Stmt → Prop
  | op {T Δ o} : Shaped P T Δ (.op o)
  | seq {T Δ s₁ s₂} : Shaped P T Δ s₁ → Shaped P T Δ s₂ → Shaped P T Δ (.seq s₁ s₂)
  | choice {T Δ s₁ s₂} : Shaped P T Δ s₁ → Shaped P T Δ s₂ → Shaped P T Δ (.choice s₁ s₂)
  | loop {T Δ s} : Shaped P T Δ s → Shaped P T Δ (.loop s)
  | letClosure {T Δ x k} {ps : Params} {r body rest} :
      Shaped P r (ps ++ (selfShapes (some x) (.fn k ps.types r) ++ Δ)) body → Ends r body →
      Shaped P T ((x, .fn k ps.types r) :: Δ) rest → Shaped P T Δ (.letClosure x k ps r body rest)
  /-- Another name repeats the type, ceiling included. -/
  | letAlias {T Δ x k y rest t} : lookup Δ y = some t → t.ceiling = k → Shaped P T ((x, t) :: Δ) rest →
      Shaped P T Δ (.letAlias x k y rest)
  | callClosure {T Δ x g args k ts r rest} : lookup Δ g = some (.fn k ts r) → ArgsShaped Δ ts args →
      Shaped P T ((x, r) :: Δ) rest → Shaped P T Δ (.callClosure x g args ts r rest)
  | callFun {T Δ x f args inst rest d} : P.fns f = some d →
      ArgsShaped Δ (d.params.types.map (Ty.subst (instFun inst))) args →
      Shaped P T ((x, d.ret.subst (instFun inst)) :: Δ) rest → Shaped P T Δ (.callFun x f args inst rest)
  | ret {T Δ a t} : lookup Δ a = some t → ReturnShaped t T → Shaped P T Δ (.ret T a)
  | letVal {T Δ x ex rest t} : ValueShaped P Δ ex t → Shaped P T ((x, t) :: Δ) rest →
      Shaped P T Δ (.letVal x ex rest)
  | tryOk {T Δ x ty y rest t e rem} : lookup Δ y = some (.result t e rem) → TyFits t ty →
      Shaped P T ((x, ty) :: Δ) rest → Shaped P T Δ (.tryOk x ty y rest)
  | matchTag {T Δ y tag z s₁ s₂ t pt} : lookup Δ y = some t → armType P t tag = some pt →
      Shaped P T ((z, pt) :: Δ) s₁ → Shaped P T ((y, t.without tag) :: Δ) s₂ →
      Shaped P T Δ (.matchTag y tag z s₁ s₂)
  | noMatch {T Δ y t} : lookup Δ y = some t → t.exhausted → Shaped P T Δ (.noMatch y)

/-- Every function's body is shaped, with its parameters' types, and ends with
what the function returns. -/
def ShapeOk (P : Program) : Prop :=
  ∀ f d, P.fns f = some d → Shaped P d.ret d.params d.body ∧ Ends d.ret d.body

mutual
/-- `Has P t v`: `v` is a value of type `t`, with no type parameter left in
`t`. A closure's body is shaped in the environment it captured, whatever
profiles that environment's type parameters stood for. -/
inductive Has (P : Program) : Ty → Val → Prop
  | closure {θ Δ own k k' ps r body env ks} : EnvShaped P θ Δ env →
      Shaped P r (ps ++ (selfShapes own (.fn k' (Params.types ps) r) ++ Δ)) body → Ends r body →
      Has P (.fn k (ps.types.map (Ty.subst θ)) (r.subst θ)) (.closure own ps r body env ks)
  | pool {p} : Has P (.pool (.prof p)) (.pool p)
  | base {b} : Has P (.base b) (.base b)
  | ok {t e rem v} : "Ok" ∈ rem → Has P t v → Has P (.result t e rem) (.ok v)
  | err {t e rem v} : "Err" ∈ rem → Has P e v → Has P (.result t e rem) (.err v)
  | variant {e rem tag t v} : P.payload e tag = some t → tag ∈ rem → Has P t v →
      Has P (.enum e rem) (.variant e tag v)

/-- Each name holds a value of its type, with the type parameters standing
for what `θ` says. -/
inductive EnvShaped (P : Program) : (Name → PTy) → Shapes → Env → Prop
  | nil {θ} : EnvShaped P θ [] []
  | cons {θ x t v Δ ρ} : Has P (t.subst θ) v → EnvShaped P θ Δ ρ →
      EnvShaped P θ ((x, t) :: Δ) ((x, v) :: ρ)
end

/-- A run reaches something it cannot do: a call to a name with no value,
to something other than a closure, or to a closure of another type than
the call says; arguments that do not conform to their parameters' types;
an unknown function; a value given back that does not conform to the type
that is returned, or none; a value made from a name with none, or for a variant
nobody declared; a value that does not conform to the type declared
for it; a `?` on something other than a `Result`; a `match` on something
other than an enum or a `Result`, or one no arm of which matches.
`Interpreter.lean` proves that nothing the core's rules allow is missing here
(`interp_means`) and that each of these can happen (`interp_stuck_iff`).
A failure the program is given to handle is not one of these: that is
`Eval.fail`, or the `Err` a later `letVal` binds. -/
inductive Stuck (P : Program) : Env → Stmt → Prop
  | callUnbound {ρ x g args ts r rest} : lookup ρ g = none → Stuck P ρ (.callClosure x g args ts r rest)
  | callNotClosure {ρ x g args ts r rest v} : lookup ρ g = some v →
      (∀ own ps r' body ρ' ks, v ≠ .closure own ps r' body ρ' ks) → Stuck P ρ (.callClosure x g args ts r rest)
  | callType {ρ x g args ts r rest own ps r' body ρ' ks} : lookup ρ g = some (.closure own ps r' body ρ' ks) →
      (agrees ts ps.types && r.agree r') = false → Stuck P ρ (.callClosure x g args ts r rest)
  | callArgType {ρ x g args ts r rest own ps r' body ρ' ks} : lookup ρ g = some (.closure own ps r' body ρ' ks) →
      ¬ ArgsConform ρ ts args → Stuck P ρ (.callClosure x g args ts r rest)
  | callBody {ρ x g args ts r rest own ps r' body ρ' ks ρa} : lookup ρ g = some (.closure own ps r' body ρ' ks) →
      agrees ts ps.types = true → r.agree r' = true → ArgsConform ρ ts args → BindArgs ρ ps args ρa →
      Stuck P (ρa ++ (selfEnv own (.closure own ps r' body ρ' ks) ++ ρ')) body →
      Stuck P ρ (.callClosure x g args ts r rest)
  | callReturns {ρ cs x g args ts r rest own ps r' body ρ' ks ρa t e v} :
      lookup ρ g = some (.closure own ps r' body ρ' ks) →
      agrees ts ps.types = true → r.agree r' = true → ArgsConform ρ ts args → BindArgs ρ ps args ρa →
      Eval P (ρa ++ (selfEnv own (.closure own ps r' body ρ' ks) ++ ρ')) cs body t e →
      e.value r' = some v → ¬ Conforms r' v → Stuck P ρ (.callClosure x g args ts r rest)
  | callRest {ρ cs x g args ts r rest own ps r' body ρ' ks ρa t e v} :
      lookup ρ g = some (.closure own ps r' body ρ' ks) →
      agrees ts ps.types = true → r.agree r' = true → ArgsConform ρ ts args → BindArgs ρ ps args ρa →
      Eval P (ρa ++ (selfEnv own (.closure own ps r' body ρ' ks) ++ ρ')) cs body t e →
      e.value r' = some v → Conforms r' v → Stuck P ((x, v.underCeiling r.ceiling) :: ρ) rest →
      Stuck P ρ (.callClosure x g args ts r rest)
  | funUnknown {ρ x f args inst rest} : P.fns f = none → Stuck P ρ (.callFun x f args inst rest)
  | funArgType {ρ x f args inst rest d} : P.fns f = some d → ¬ ArgsConform ρ d.params.types args →
      Stuck P ρ (.callFun x f args inst rest)
  | funBody {ρ x f args inst rest d ρf} : P.fns f = some d → ArgsConform ρ d.params.types args →
      BindArgs ρ d.params args ρf → Stuck P ρf d.body → Stuck P ρ (.callFun x f args inst rest)
  | funReturns {ρ cs x f args inst rest d ρf t e v} : P.fns f = some d → ArgsConform ρ d.params.types args →
      BindArgs ρ d.params args ρf → Eval P ρf cs d.body t e → e.value d.ret = some v → ¬ Conforms d.ret v →
      Stuck P ρ (.callFun x f args inst rest)
  | funRest {ρ cs x f args inst rest d ρf t e v} : P.fns f = some d → ArgsConform ρ d.params.types args →
      BindArgs ρ d.params args ρf → Eval P ρf cs d.body t e → e.value d.ret = some v → Conforms d.ret v →
      Stuck P ((x, v.underCeiling d.ret.ceiling) :: ρ) rest → Stuck P ρ (.callFun x f args inst rest)
  | retUnbound {ρ T a} : lookup ρ a = none → Stuck P ρ (.ret T a)
  | aliasUnbound {ρ x k y rest} : lookup ρ y = none → Stuck P ρ (.letAlias x k y rest)
  | aliasRest {ρ x k y rest v} : lookup ρ y = some v → Stuck P ((x, v.underCeiling k) :: ρ) rest →
      Stuck P ρ (.letAlias x k y rest)
  | closureRest {ρ x k ps r body rest} : Stuck P ((x, .closure (some x) ps r body ρ k.toList) :: ρ) rest →
      Stuck P ρ (.letClosure x k ps r body rest)
  | valNone {ρ x ex rest} : (∀ v, ¬ EvalV P ρ ex v) → Stuck P ρ (.letVal x ex rest)
  | valRest {ρ x ex rest v} : EvalV P ρ ex v → Stuck P ((x, v) :: ρ) rest → Stuck P ρ (.letVal x ex rest)
  | tryUnbound {ρ x ty y rest} : lookup ρ y = none → Stuck P ρ (.tryOk x ty y rest)
  | tryNotResult {ρ x ty y rest v} : lookup ρ y = some v → (∀ w, v ≠ .ok w) → (∀ w, v ≠ .err w) →
      Stuck P ρ (.tryOk x ty y rest)
  | tryType {ρ x ty y rest v} : lookup ρ y = some (.ok v) → ¬ Conforms ty v →
      Stuck P ρ (.tryOk x ty y rest)
  | tryRest {ρ x ty y rest v} : lookup ρ y = some (.ok v) → Stuck P ((x, v.underCeiling ty.ceiling) :: ρ) rest →
      Stuck P ρ (.tryOk x ty y rest)
  | matchUnbound {ρ y tag z s₁ s₂} : lookup ρ y = none → Stuck P ρ (.matchTag y tag z s₁ s₂)
  | matchNotTagged {ρ y tag z s₁ s₂ v} : lookup ρ y = some v → v.tagOf = none →
      Stuck P ρ (.matchTag y tag z s₁ s₂)
  | matchThen {ρ y tag z s₁ s₂ v pv} : lookup ρ y = some v → v.tagOf = some (tag, pv) →
      Stuck P ((z, pv) :: ρ) s₁ → Stuck P ρ (.matchTag y tag z s₁ s₂)
  | matchElse {ρ y tag z s₁ s₂ v tag' pv} : lookup ρ y = some v → v.tagOf = some (tag', pv) →
      tag' ≠ tag → Stuck P ((y, v) :: ρ) s₂ → Stuck P ρ (.matchTag y tag z s₁ s₂)
  | noMatch {ρ y} : Stuck P ρ (.noMatch y)
  | seqLeft {ρ s₁ s₂} : Stuck P ρ s₁ → Stuck P ρ (.seq s₁ s₂)
  | seqRight {ρ cs s₁ s₂ t} : Eval P ρ cs s₁ t .went → Stuck P ρ s₂ → Stuck P ρ (.seq s₁ s₂)
  | choiceLeft {ρ s₁ s₂} : Stuck P ρ s₁ → Stuck P ρ (.choice s₁ s₂)
  | choiceRight {ρ s₁ s₂} : Stuck P ρ s₂ → Stuck P ρ (.choice s₁ s₂)
  | loopBody {ρ body} : Stuck P ρ body → Stuck P ρ (.loop body)
  | loopAgain {ρ cs body t} : Eval P ρ cs body t .went → Stuck P ρ (.loop body) →
      Stuck P ρ (.loop body)

/-! ### Lemmas about types -/

theorem Ty.subst_subst (ι θ : Name → PTy) : ∀ t : Ty,
    (t.subst ι).subst θ = t.subst (fun v => (ι v).subst θ)
  | .fn k ts r => by
    simp only [Ty.subst, List.map_map, Ty.subst_subst ι θ r]
    congr 1
    apply List.map_congr_left
    intro t _
    exact Ty.subst_subst ι θ t
  | .pool (.prof _) => by simp only [Ty.subst, PTy.subst]
  | .pool (.var _) => by simp only [Ty.subst, PTy.subst]
  | .base _ => by simp only [Ty.subst]
  | .result t e _ => by simp only [Ty.subst, Ty.subst_subst ι θ t, Ty.subst_subst ι θ e]
  | .enum _ _ => by simp only [Ty.subst]

/-- What a variant carries has no type parameter in it. -/
theorem Program.payload_subst {P : Program} {e tag t} (h : P.payload e tag = some t) (θ : Name → PTy) :
    t.subst θ = t := by
  unfold Program.payload at h
  split at h
  · rename_i vs _
    cases hl : lookup vs tag with
    | none => rw [hl] at h; cases h
    | some u =>
      rw [hl] at h
      cases h
      rw [Ty.subst_subst]
      rfl
  · cases h

theorem TyFits.subst {θ : Name → PTy} : ∀ {t t' : Ty}, TyFits t t' → TyFits (t.subst θ) (t'.subst θ)
  | _, _, .refl => .refl
  | _, _, .fn => by simp only [Ty.subst]; exact .fn
  | _, _, .enum h => by simp only [Ty.subst]; exact .enum h
  | _, _, .result h₁ h₂ h => by
    simp only [Ty.subst]
    exact .result (TyFits.subst h₁) (TyFits.subst h₂) h

theorem lookup_mem_keys {α} {x : Name} {a : α} : ∀ {l : List (Name × α)},
    lookup l x = some a → x ∈ l.map Prod.fst
  | [], h => by simp [lookup] at h
  | (y, b) :: l, h => by
    by_cases hyx : y = x
    · subst hyx
      simp
    · simp only [lookup, hyx, ite_false] at h
      exact List.mem_cons_of_mem _ (lookup_mem_keys h)

/-- A variant with a payload is one of its enum's. -/
theorem Program.payload_mem {P : Program} {e tag t vs} (h : P.payload e tag = some t) (hvs : P.enums e = some vs) :
    tag ∈ vs.map Prod.fst := by
  unfold Program.payload at h
  rw [hvs] at h
  simp only at h
  cases hl : lookup vs tag with
  | none => rw [hl] at h; cases h
  | some u => exact lookup_mem_keys hl

mutual
/-- Two types that are the same once their type parameters stand for
something are the same as far as a run can tell. -/
theorem Ty.agree_of_subst {θ θ' : Name → PTy} : ∀ (t u : Ty), t.subst θ = u.subst θ' → t.agree u = true
  | .fn k ts r, u, h => by
    cases u with
    | fn k' us r' =>
      simp only [Ty.subst, Ty.fn.injEq] at h
      simp only [Ty.agree, h.1, decide_true, agrees_of_subst ts us h.2.1, Ty.agree_of_subst r r' h.2.2,
        Bool.and_self]
    | _ => simp [Ty.subst] at h
  | .pool p, u, h => by
    cases u with
    | pool q =>
      simp only [Ty.subst, Ty.pool.injEq] at h
      cases p <;> cases q <;> first | rfl | skip
      simp only [PTy.subst, PTy.prof.injEq] at h
      simp only [Ty.agree, PTy.agree, h, decide_true]
    | _ => simp [Ty.subst] at h
  | .base b, u, h => by
    cases u with
    | base c =>
      simp only [Ty.subst, Ty.base.injEq] at h
      simp only [Ty.agree, h, decide_true]
    | _ => simp [Ty.subst] at h
  | .result t e _, u, h => by
    cases u with
    | result t' e' _ =>
      simp only [Ty.subst, Ty.result.injEq] at h
      simp only [Ty.agree, Ty.agree_of_subst t t' h.1, Ty.agree_of_subst e e' h.2.1, Bool.and_self]
    | _ => simp [Ty.subst] at h
  | .enum e _, u, h => by
    cases u with
    | enum e' _ =>
      simp only [Ty.subst, Ty.enum.injEq] at h
      simp only [Ty.agree, h.1, decide_true]
    | _ => simp [Ty.subst] at h

theorem agrees_of_subst {θ θ' : Name → PTy} : ∀ (ts us : List Ty),
    ts.map (Ty.subst θ) = us.map (Ty.subst θ') → agrees ts us = true
  | [], [], _ => rfl
  | [], _ :: _, h => by cases h
  | _ :: _, [], h => by cases h
  | t :: ts, u :: us, h => by
    simp only [List.map_cons, List.cons.injEq] at h
    simp only [agrees, Ty.agree_of_subst t u h.1, agrees_of_subst ts us h.2, Bool.and_self]
end

theorem Has.closure_inv {P k ts r v} (h : Has P (.fn k ts r) v) :
    ∃ own ps r' body env ks, v = .closure own ps r' body env ks ∧ ∃ θ Δ k', ts = ps.types.map (Ty.subst θ) ∧
      r = r'.subst θ ∧ EnvShaped P θ Δ env ∧
      Shaped P r' (ps ++ (selfShapes own (.fn k' ps.types r') ++ Δ)) body ∧ Ends r' body := by
  cases h with
  | closure he hb hends => exact ⟨_, _, _, _, _, _, rfl, _, _, _, rfl, rfl, he, hb, hends⟩

theorem Has.fits {P} : ∀ {t t'}, TyFits t t' → ∀ {v}, Has P t v → Has P t' v
  | _, _, .refl, _, h => h
  | _, _, .fn, _, h => by
    obtain ⟨_, _, _, _, _, _, rfl, _, _, _, rfl, rfl, he, hb, hends⟩ := h.closure_inv
    exact Has.closure he hb hends
  | _, _, .enum hr, _, h => by
    cases h with
    | variant hp hin hv => exact Has.variant hp (hr _ hin) hv
  | _, _, .result h₁ h₂ hr, _, h => by
    cases h with
    | ok hin hv => exact Has.ok (hr _ hin) (Has.fits h₁ hv)
    | err hin hv => exact Has.err (hr _ hin) (Has.fits h₂ hv)

/-- What a run checks follows from the type: with the type parameters
erased, a value of a type conforms to it. -/
theorem Has.conforms {P} {θ : Name → PTy} : ∀ {t : Ty} {v : Val}, Has P (t.subst θ) v → Conforms t v
  | .fn k ts r, v, h => by
    simp only [Ty.subst] at h
    obtain ⟨_, _, _, _, _, _, rfl, _, _, _, hts, hr, _⟩ := h.closure_inv
    exact ⟨agrees_of_subst _ _ hts, Ty.agree_of_subst _ _ hr⟩
  | .pool (.prof p), v, h => by
    simp only [Ty.subst, PTy.subst] at h
    cases h
    simp [Conforms]
  | .pool (.var w), v, h => by
    simp only [Ty.subst, PTy.subst] at h
    generalize θ w = q at h
    cases h
    simp [Conforms]
  | .base b, v, h => by
    simp only [Ty.subst] at h
    cases h
    simp [Conforms]
  | .result t e rem, v, h => by
    simp only [Ty.subst] at h
    cases h with
    | ok hin hv => exact ⟨hin, Has.conforms hv⟩
    | err hin hv => exact ⟨hin, Has.conforms hv⟩
  | .enum e rem, v, h => by
    simp only [Ty.subst] at h
    cases h with
    | variant _ hin _ => exact ⟨rfl, hin⟩

theorem Has.underCeiling {P t v} (h : Has P t v) (k : Option Ceiling) :
    Has P t (v.underCeiling k) := by
  cases k with
  | none => exact h
  | some c =>
    cases h with
    | closure he hb hends => exact Has.closure he hb hends
    | pool => exact Has.pool
    | base => exact Has.base
    | ok hin hv => exact Has.ok hin hv
    | err hin hv => exact Has.err hin hv
    | variant hp hin hv => exact Has.variant hp hin hv

/-- What a matching arm binds has the type the arm gives it. -/
theorem Has.payload {P} {θ : Name → PTy} {t pt : Ty} {v pv : Val} {tag : Name} (h : Has P (t.subst θ) v)
    (ht : v.tagOf = some (tag, pv)) (ha : armType P t tag = some pt) : Has P (pt.subst θ) pv := by
  cases t with
  | enum e rem =>
    simp only [Ty.subst] at h
    cases h with
    | variant hp hin hv =>
      simp only [Val.tagOf, Option.some.injEq, Prod.mk.injEq] at ht
      obtain ⟨rfl, rfl⟩ := ht
      simp only [armType, hin, ite_true, hp, Option.some.injEq] at ha
      subst ha
      rw [Program.payload_subst hp]
      exact hv
  | result t e rem =>
    simp only [Ty.subst] at h
    cases h with
    | ok hin hv =>
      simp only [Val.tagOf, Option.some.injEq, Prod.mk.injEq] at ht
      obtain ⟨rfl, rfl⟩ := ht
      simp only [armType, hin, ite_true, Option.some.injEq] at ha
      subst ha
      exact hv
    | err hin hv =>
      simp only [Val.tagOf, Option.some.injEq, Prod.mk.injEq] at ht
      obtain ⟨rfl, rfl⟩ := ht
      have harm : armType P (.result t e rem) "Err" = some e := by
        unfold armType
        simp only [hin, ↓reduceIte]
        rfl
      rw [harm] at ha
      cases ha
      exact hv
  | fn _ _ _ => simp [armType] at ha
  | pool _ => simp [armType] at ha
  | base _ => simp [armType] at ha

/-- A value that did not match an arm is one of the variants left. -/
theorem Has.without {P} {θ : Name → PTy} {t : Ty} {v pv : Val} {tag tag' : Name} (h : Has P (t.subst θ) v)
    (ht : v.tagOf = some (tag', pv)) (hne : tag' ≠ tag) : Has P ((t.without tag).subst θ) v := by
  cases t with
  | enum e rem =>
    simp only [Ty.subst] at h
    simp only [Ty.without, Ty.subst]
    cases h with
    | variant hp hin hv =>
      simp only [Val.tagOf, Option.some.injEq, Prod.mk.injEq] at ht
      obtain ⟨rfl, rfl⟩ := ht
      exact Has.variant hp (List.mem_filter.mpr ⟨hin, by simp [hne]⟩) hv
  | result t e rem =>
    simp only [Ty.subst] at h
    simp only [Ty.without, Ty.subst]
    cases h with
    | ok hin hv =>
      simp only [Val.tagOf, Option.some.injEq, Prod.mk.injEq] at ht
      obtain ⟨rfl, rfl⟩ := ht
      exact Has.ok (List.mem_filter.mpr ⟨hin, by simp [hne]⟩) hv
    | err hin hv =>
      simp only [Val.tagOf, Option.some.injEq, Prod.mk.injEq] at ht
      obtain ⟨rfl, rfl⟩ := ht
      exact Has.err (List.mem_filter.mpr ⟨hin, by simp [hne]⟩) hv
  | fn _ _ _ => exact h
  | pool _ => exact h
  | base _ => exact h

theorem Has.not_exhausted {P} {θ : Name → PTy} {t : Ty} {v : Val} (h : Has P (t.subst θ) v) (hx : t.exhausted) : False := by
  cases t with
  | enum e rem =>
    simp only [Ty.exhausted] at hx
    subst hx
    simp only [Ty.subst] at h
    cases h with
    | variant _ hin _ => cases hin
  | result t e rem =>
    simp only [Ty.exhausted] at hx
    subst hx
    simp only [Ty.subst] at h
    cases h with
    | ok hin _ => cases hin
    | err hin _ => cases hin
  | fn _ _ _ => exact hx
  | pool _ => exact hx
  | base _ => exact hx

/-- A value of a type a `match` arm can take is a variant. -/
theorem Has.tagged {P} {θ : Name → PTy} {t pt : Ty} {v : Val} {tag : Name} (h : Has P (t.subst θ) v) (ha : armType P t tag = some pt) :
    v.tagOf ≠ none := by
  cases t with
  | enum e rem =>
    simp only [Ty.subst] at h
    cases h
    simp [Val.tagOf]
  | result t e rem =>
    simp only [Ty.subst] at h
    cases h <;> simp [Val.tagOf]
  | fn _ _ _ => simp [armType] at ha
  | pool _ => simp [armType] at ha
  | base _ => simp [armType] at ha

theorem Has.result_inv {P t e rem v} (h : Has P (.result t e rem) v) :
    (∃ w, v = .ok w ∧ Has P t w) ∨ (∃ w, v = .err w) := by
  cases h with
  | ok _ hv => exact Or.inl ⟨_, rfl, hv⟩
  | err _ _ => exact Or.inr ⟨_, rfl⟩

/-! ### Lemmas about environments -/

theorem EnvShaped.find {P θ x} : ∀ {Δ ρ}, EnvShaped P θ Δ ρ → ∀ {t}, lookup Δ x = some t →
    ∃ v, lookup ρ x = some v ∧ Has P (t.subst θ) v := by
  intro Δ ρ h
  induction ρ generalizing Δ with
  | nil =>
    cases h
    intro t ht
    simp [lookup] at ht
  | cons yv ρ ih =>
    obtain ⟨y, v⟩ := yv
    cases h with
    | @cons _ _ s _ Δ' _ hv hr =>
      intro t ht
      by_cases hyx : y = x
      · subst hyx
        simp [lookup] at ht
        subst ht
        exact ⟨v, by simp [lookup], hv⟩
      · simp [lookup, hyx] at ht
        obtain ⟨w, hw, hws⟩ := ih hr ht
        exact ⟨w, by simp [lookup, hyx, hw], hws⟩

/-- What `find` says when the value is known already. -/
theorem EnvShaped.at {P θ Δ ρ x t v} (h : EnvShaped P θ Δ ρ) (ht : lookup Δ x = some t)
    (hv : lookup ρ x = some v) : Has P (t.subst θ) v := by
  obtain ⟨v', hv', h⟩ := h.find ht
  rw [hv] at hv'
  cases hv'
  exact h

theorem EnvShaped.append {P θ Δ₂ ρ₂} (h₂ : EnvShaped P θ Δ₂ ρ₂) :
    ∀ {ρ₁ Δ₁}, EnvShaped P θ Δ₁ ρ₁ → EnvShaped P θ (Δ₁ ++ Δ₂) (ρ₁ ++ ρ₂) := by
  intro ρ₁
  induction ρ₁ with
  | nil =>
    intro Δ₁ h₁
    cases h₁
    exact h₂
  | cons xv ρ ih =>
    intro Δ₁ h₁
    cases h₁ with
    | cons hv hr => exact EnvShaped.cons hv (ih hr)

/-- A value a shaped `let` binds has the type its name gets. -/
theorem evalV_has {P θ Δ ρ ex v t} (he : EnvShaped P θ Δ ρ) (h : EvalV P ρ ex v) (ht : ValueShaped P Δ ex t) :
    Has P (t.subst θ) v := by
  cases h with
  | pool => cases ht; simp only [Ty.subst, PTy.subst]; exact Has.pool
  | outcomeOk => cases ht; simp only [Ty.res, Ty.subst]; exact Has.ok (by decide) Has.base
  | outcomeErr => cases ht; simp only [Ty.res, Ty.subst]; exact Has.err (by decide) Has.base
  | lit => cases ht; simp only [Ty.subst]; exact Has.base
  | ok hl =>
    cases ht with
    | ok hy hf =>
      simp only [Ty.res, Ty.subst]
      exact Has.ok (by decide) ((Has.fits (TyFits.subst hf) (he.at hy hl)).underCeiling _)
  | err hl =>
    cases ht with
    | err hy hf =>
      simp only [Ty.res, Ty.subst]
      exact Has.err (by decide) ((Has.fits (TyFits.subst hf) (he.at hy hl)).underCeiling _)
  | variant hp hl =>
    cases ht with
    | variant hvs hp' hy hf =>
      rw [hp] at hp'
      cases hp'
      simp only [Ty.subst]
      have hw := Has.fits (TyFits.subst hf) (he.at hy hl)
      rw [Program.payload_subst hp] at hw
      exact Has.variant hp (Program.payload_mem hp hvs) (hw.underCeiling _)
  | empty hp =>
    cases ht with
    | empty hvs hp' =>
      simp only [Ty.subst]
      exact Has.variant hp' (Program.payload_mem hp' hvs) Has.base

/-- A shaped `let` finds a value to bind. -/
theorem valueShaped_evalV {P θ Δ ρ ex t} (he : EnvShaped P θ Δ ρ) (ht : ValueShaped P Δ ex t) :
    ∃ v, EvalV P ρ ex v := by
  cases ht with
  | pool => exact ⟨_, .pool⟩
  | outcome => exact ⟨_, .outcomeOk⟩
  | lit => exact ⟨_, .lit⟩
  | ok hy _ => obtain ⟨_, hl, _⟩ := he.find hy; exact ⟨_, .ok hl⟩
  | err hy _ => obtain ⟨_, hl, _⟩ := he.find hy; exact ⟨_, .err hl⟩
  | variant _ hp hy _ => obtain ⟨_, hl, _⟩ := he.find hy; exact ⟨_, .variant hp hl⟩
  | empty _ hp => exact ⟨_, .empty hp⟩

/-- A run checks what a shaped call passes and finds it conforms. `us` are
the types the call was checked against and `ts` the ones the run checks,
which are the same once their type parameters stand for something. -/
theorem argsConform_of_shaped {P θ θ' Δ ρ} (h : EnvShaped P θ Δ ρ) :
    ∀ {us ts as}, ArgsShaped Δ us as → us.map (Ty.subst θ) = ts.map (Ty.subst θ') → ArgsConform ρ ts as
  | [], [], [], _, _ => ArgsConform.nil
  | u :: us, t :: ts, a :: as, ha, heq => by
    simp only [List.map_cons, List.cons.injEq] at heq
    cases ha with
    | cons hl hf hr =>
      obtain ⟨v, hv, hvs⟩ := h.find hl
      have hvt := Has.fits (TyFits.subst (θ := θ) hf) hvs
      rw [heq.1] at hvt
      exact ArgsConform.cons hv (Has.conforms hvt) (argsConform_of_shaped h hr heq.2)
  | [], _, _ :: _, ha, _ => by cases ha
  | _ :: _, _, [], ha, _ => by cases ha
  | [], _ :: _, _, _, heq => by cases heq
  | _ :: _, [], _, _, heq => by cases heq

/-- The callee's parameters hold values of their types. -/
theorem bindArgs_shaped {P θ θ' Δ ρ} (h : EnvShaped P θ Δ ρ) :
    ∀ {ps as ρf}, BindArgs ρ ps as ρf → ∀ {us}, ArgsShaped Δ us as →
    us.map (Ty.subst θ) = (Params.types ps).map (Ty.subst θ') → EnvShaped P θ' ps ρf := by
  intro ps as ρf hbind
  induction hbind with
  | nil => intro _ _ _; exact EnvShaped.nil
  | @cons p t a ps as v ρf hl _ ih =>
    intro us ha heq
    cases ha with
    | cons hla hf hr =>
      simp only [Params.types, List.map_cons, List.cons.injEq] at heq
      have hvt := Has.fits (TyFits.subst (θ := θ) hf) (h.at hla hl)
      rw [heq.1] at hvt
      exact EnvShaped.cons (hvt.underCeiling _) (ih hr heq.2)

/-! ### What a call gets -/

theorem Eval.not_gives {P ρ cs s t e} (h : Eval P ρ cs s t e) : e = .went → s.gives = false := by
  induction h with
  | opEffect _ => intro _; rfl
  | opNothing => intro _; rfl
  | fail => intro h; cases h
  | seq _ _ _ ih => exact ih
  | seqStop _ hne _ => intro h; exact absurd h hne
  | choiceLeft _ ih => intro h; simp only [Stmt.gives, ih h, Bool.false_and]
  | choiceRight _ ih => intro h; simp only [Stmt.gives, ih h, Bool.and_false]
  | letClosure _ ih => exact ih
  | letAlias _ _ ih => exact ih
  | callClosure _ _ _ _ _ _ _ _ _ _ ih => exact ih
  | callClosureFails => intro h; cases h
  | callFun _ _ _ _ _ _ _ _ ih => exact ih
  | callFunFails => intro h; cases h
  | ret _ => intro h; cases h
  | loopDone => intro _; rfl
  | loopStep _ _ _ ih => exact ih
  | loopStop _ hne _ => intro h; exact absurd h hne
  | letVal _ _ ih => exact ih
  | tryOk _ _ _ ih => exact ih
  | tryErr _ => intro h; cases h
  | matchThen _ _ _ ih => intro h; simp only [Stmt.gives, ih h, Bool.false_and]
  | matchElse _ _ _ _ ih => intro h; simp only [Stmt.gives, ih h, Bool.and_false]

/-- What a call gets has the type that is returned. -/
theorem End.value_has {P ρ cs body t e θ} {T : Ty} {v : Val} (h : Eval P ρ cs body t e) (hends : Ends T body)
    (hv : e.value T = some v) (hg : ∀ w, e = .gave w → Has P (T.subst θ) w) : Has P (T.subst θ) v := by
  cases e with
  | gave w => cases hv; exact hg _ rfl
  | went =>
    cases hv
    rcases hends.1 with rfl | hgives
    · simp only [Ty.void, Ty.subst]; exact Has.base
    · rw [h.not_gives rfl] at hgives; cases hgives
  | failed =>
    cases T with
    | result t e rem =>
      cases hv
      obtain ⟨rfl, hin⟩ := hends.2 _ _ _ rfl
      simp only [Ty.subst]
      exact Has.err hin Has.base
    | _ => cases hv

theorem Has.not_result {P θ} {t : Ty} {v : Val} (h : Has P (t.subst θ) v) (hr : t.kind.isResult = false) (T : Ty) (e : Ty)
    (rem : List Name) : (Ty.result T e rem).wrap v = .ok (v.underCeiling T.ceiling) := by
  have hc := h.conforms
  cases v with
  | ok w =>
    cases t with
    | pool p => cases p <;> simp [Conforms] at hc
    | result => simp [Ty.kind, Kind.isResult] at hr
    | _ => simp [Conforms] at hc
  | err w =>
    cases t with
    | pool p => cases p <;> simp [Conforms] at hc
    | result => simp [Ty.kind, Kind.isResult] at hr
    | _ => simp [Conforms] at hc
  | _ => rfl

/-- What is given back has the type that is returned. -/
theorem ReturnShaped.has {P θ t} {T : Ty} {v : Val} (h : ReturnShaped t T) (hv : Has P (t.subst θ) v) :
    Has P (T.subst θ) (T.wrap v) := by
  cases h with
  | same hf =>
    have hv := Has.fits (TyFits.subst hf) hv
    cases T with
    | result t' e rem =>
      simp only [Ty.subst] at hv ⊢
      cases hv with
      | ok hin hw => exact Has.ok hin hw
      | err hin hw => exact Has.err hin hw
    | _ => exact hv
  | wrapped hr hin hf =>
    rw [hv.not_result hr]
    simp only [Ty.subst]
    exact Has.ok hin ((Has.fits (TyFits.subst hf) hv).underCeiling _)

/-- A closure's body is shaped in the environment a shaped call runs it in. -/
theorem closure_shaped {P θ Δ ρ g k ts r own ps r' body ρ' ks args ρa} (he : EnvShaped P θ Δ ρ)
    (hx : lookup Δ g = some (.fn k ts r)) (hl : lookup ρ g = some (.closure own ps r' body ρ' ks))
    (hargs : ArgsShaped Δ ts args) (hbind : BindArgs ρ ps args ρa) :
    ∃ θ' Δ', Shaped P r' Δ' body ∧ Ends r' body ∧ r.subst θ = r'.subst θ' ∧
      EnvShaped P θ' Δ' (ρa ++ (selfEnv own (.closure own ps r' body ρ' ks) ++ ρ')) := by
  have hv := he.at hx hl
  simp only [Ty.subst] at hv
  obtain ⟨_, _, _, _, _, _, heq, θ', Δ', k', hts, hr, hec, hbody, hends⟩ := hv.closure_inv
  cases heq
  refine ⟨θ', _, hbody, hends, hr, EnvShaped.append (EnvShaped.append hec ?_) (bindArgs_shaped he hbind hargs hts)⟩
  cases own with
  | none => exact EnvShaped.nil
  | some x =>
    refine EnvShaped.cons ?_ EnvShaped.nil
    simp only [Ty.subst]
    exact Has.closure hec hbody hends

/-- A function's parameters hold values of their types, with its type
parameters standing for what the call gave them. -/
theorem fun_shaped {P θ Δ ρ d args ρf} {inst : List (Name × PTy)} (he : EnvShaped P θ Δ ρ)
    (hargs : ArgsShaped Δ (Params.types d |>.map (Ty.subst (instFun inst))) args) (hbind : BindArgs ρ d args ρf) :
    EnvShaped P (fun v => (instFun inst v).subst θ) d ρf :=
  bindArgs_shaped he hbind hargs (by rw [List.map_map]; exact List.map_congr_left fun t _ => Ty.subst_subst _ θ t)

/-- What a shaped body gives back is of the type it returns: the fourth
promise, for what functions return. -/
theorem eval_shaped {P} (hP : ShapeOk P) :
    ∀ {ρ cs s t e}, Eval P ρ cs s t e → ∀ {T Δ θ}, Shaped P T Δ s → EnvShaped P θ Δ ρ →
    ∀ v, e = .gave v → Has P (T.subst θ) v := by
  intro ρ cs s t e h
  induction h with
  | opEffect _ => intro _ _ _ _ _ v hv; cases hv
  | opNothing => intro _ _ _ _ _ v hv; cases hv
  | fail => intro _ _ _ _ _ v hv; cases hv
  | loopDone => intro _ _ _ _ _ v hv; cases hv
  | tryErr _ => intro _ _ _ _ _ v hv; cases hv
  | callClosureFails => intro _ _ _ _ _ v hv; cases hv
  | callFunFails => intro _ _ _ _ _ v hv; cases hv
  | seq _ _ _ ih => intro _ _ _ hs he; cases hs with | seq _ h₂ => exact ih h₂ he
  | seqStop _ _ ih => intro _ _ _ hs he; cases hs with | seq h₁ _ => exact ih h₁ he
  | choiceLeft _ ih => intro _ _ _ hs he; cases hs with | choice h₁ _ => exact ih h₁ he
  | choiceRight _ ih => intro _ _ _ hs he; cases hs with | choice _ h₂ => exact ih h₂ he
  | loopStep _ _ _ ih => intro _ _ _ hs he; exact ih hs he
  | loopStop _ _ ih => intro _ _ _ hs he; cases hs with | loop hb => exact ih hb he
  | letClosure _ ih =>
    intro _ _ _ hs he
    cases hs with
    | letClosure hb hends hr =>
      refine ih hr (EnvShaped.cons ?_ he)
      simp only [Ty.subst]
      exact Has.closure he hb hends
  | letAlias hl _ ih =>
    intro _ _ _ hs he
    cases hs with
    | letAlias hy _ hr => exact ih hr (EnvShaped.cons ((he.at hy hl).underCeiling _) he)
  | callClosure hl _ _ _ hbind hbody hv _ _ ih₁ ih₂ =>
    intro _ _ _ hs he
    cases hs with
    | callClosure hx hargs hr =>
      obtain ⟨_, _, hs', hends, heq, he'⟩ := closure_shaped he hx hl hargs hbind
      have hv := End.value_has hbody hends hv (ih₁ hs' he')
      rw [← heq] at hv
      exact ih₂ hr (EnvShaped.cons (hv.underCeiling _) he)
  | callFun hf _ hbind hbody hv _ _ ih₁ ih₂ =>
    intro _ _ θ hs he
    cases hs with
    | callFun hf' hargs hr =>
      rw [hf] at hf'
      cases hf'
      obtain ⟨hs', hends⟩ := hP _ _ hf
      have hv := End.value_has hbody hends hv (ih₁ hs' (fun_shaped he hargs hbind))
      rw [← Ty.subst_subst] at hv
      exact ih₂ hr (EnvShaped.cons (hv.underCeiling _) he)
  | ret hl =>
    intro _ _ _ hs he v hv
    cases hv
    cases hs with
    | ret hy hr => exact hr.has (he.at hy hl)
  | letVal hv _ ih =>
    intro _ _ _ hs he
    cases hs with
    | letVal ht hr => exact ih hr (EnvShaped.cons (evalV_has he hv ht) he)
  | tryOk hl _ _ ih =>
    intro _ _ _ hs he
    cases hs with
    | tryOk hy hf hr =>
      have hvs := he.at hy hl
      simp only [Ty.subst] at hvs
      rcases Has.result_inv hvs with ⟨w, hw, hws⟩ | ⟨w, hw⟩
      · cases hw
        exact ih hr (EnvShaped.cons ((Has.fits (TyFits.subst hf) hws).underCeiling _) he)
      · cases hw
  | matchThen hl htag _ ih =>
    intro _ _ _ hs he
    cases hs with
    | matchTag hy ha h₁ _ => exact ih h₁ (EnvShaped.cons (Has.payload (he.at hy hl) htag ha) he)
  | matchElse hl htag hne _ ih =>
    intro _ _ _ hs he
    cases hs with
    | matchTag hy _ _ h₂ => exact ih h₂ (EnvShaped.cons (Has.without (he.at hy hl) htag hne) he)

/-- The fourth promise for what functions return: called with values of its
parameters' types, a function gives its caller one of the type it is declared
to return, whether it ended with its last `let` or failed. -/
theorem program_returns_sound {P f d ρ cs t e v} {θ : Name → PTy} (hP : ShapeOk P) (hf : P.fns f = some d)
    (he : EnvShaped P θ d.params ρ) (h : Eval P ρ cs d.body t e) (hv : e.value d.ret = some v) :
    Has P (d.ret.subst θ) v :=
  End.value_has h (hP f d hf).2 hv (eval_shaped hP h (hP f d hf).1 he)

/-! ### The theorem -/

/-- A shaped statement, run where every name holds a value of its type,
reaches nothing it cannot do. -/
theorem shaped_not_stuck {P} (hP : ShapeOk P) :
    ∀ {ρ s}, Stuck P ρ s → ∀ {T Δ θ}, Shaped P T Δ s → EnvShaped P θ Δ ρ → False := by
  intro ρ s h
  induction h with
  | callUnbound hl =>
    intro T Δ θ hs he
    cases hs with
    | callClosure hx _ _ =>
      obtain ⟨v, hv, _⟩ := he.find hx
      rw [hl] at hv
      cases hv
  | callNotClosure hl hnc =>
    intro T Δ θ hs he
    cases hs with
    | callClosure hx _ _ =>
      have hv := he.at hx hl
      simp only [Ty.subst] at hv
      obtain ⟨_, _, _, _, _, _, rfl, _⟩ := hv.closure_inv
      exact hnc _ _ _ _ _ _ rfl
  | callType hl hne =>
    intro T Δ θ hs he
    cases hs with
    | callClosure hx _ _ =>
      have hv := he.at hx hl
      simp only [Ty.subst] at hv
      obtain ⟨_, _, _, _, _, _, heq, _, _, _, hts, hr, _⟩ := hv.closure_inv
      cases heq
      rw [agrees_of_subst _ _ hts, Ty.agree_of_subst _ _ hr] at hne
      cases hne
  | callArgType hl hnc =>
    intro T Δ θ hs he
    cases hs with
    | callClosure hx hargs _ => exact hnc (argsConform_of_shaped he hargs (θ' := θ) rfl)
  | callBody hl _ _ _ hbind _ ih =>
    intro T Δ θ hs he
    cases hs with
    | callClosure hx hargs _ =>
      obtain ⟨_, _, hs', _, _, he'⟩ := closure_shaped he hx hl hargs hbind
      exact ih hs' he'
  | callReturns hl _ _ _ hbind hbody hv hnc =>
    intro T Δ θ hs he
    cases hs with
    | callClosure hx hargs _ =>
      obtain ⟨_, _, hs', hends, _, he'⟩ := closure_shaped he hx hl hargs hbind
      exact hnc (End.value_has hbody hends hv (eval_shaped hP hbody hs' he')).conforms
  | callRest hl _ _ _ hbind hbody hv _ _ ih =>
    intro T Δ θ hs he
    cases hs with
    | callClosure hx hargs hr =>
      obtain ⟨_, _, hs', hends, heq, he'⟩ := closure_shaped he hx hl hargs hbind
      have hv := End.value_has hbody hends hv (eval_shaped hP hbody hs' he')
      rw [← heq] at hv
      exact ih hr (EnvShaped.cons (hv.underCeiling _) he)
  | funUnknown hf =>
    intro T Δ θ hs _
    cases hs with
    | callFun hf' _ _ =>
      rw [hf] at hf'
      cases hf'
  | funArgType hf hnc =>
    intro T Δ θ hs he
    cases hs with
    | callFun hf' hargs _ =>
      rw [hf] at hf'
      cases hf'
      exact hnc (argsConform_of_shaped he hargs (by rw [List.map_map]; exact List.map_congr_left fun t _ => Ty.subst_subst _ θ t))
  | funBody hf _ hbind _ ih =>
    intro T Δ θ hs he
    cases hs with
    | callFun hf' hargs _ =>
      rw [hf] at hf'
      cases hf'
      exact ih (hP _ _ hf).1 (fun_shaped he hargs hbind)
  | funReturns hf _ hbind hbody hv hnc =>
    intro T Δ θ hs he
    cases hs with
    | callFun hf' hargs _ =>
      rw [hf] at hf'
      cases hf'
      obtain ⟨hs', hends⟩ := hP _ _ hf
      exact hnc (End.value_has hbody hends hv (eval_shaped hP hbody hs' (fun_shaped he hargs hbind))).conforms
  | funRest hf _ hbind hbody hv _ _ ih =>
    intro T Δ θ hs he
    cases hs with
    | callFun hf' hargs hr =>
      rw [hf] at hf'
      cases hf'
      obtain ⟨hs', hends⟩ := hP _ _ hf
      have hv := End.value_has hbody hends hv (eval_shaped hP hbody hs' (fun_shaped he hargs hbind))
      rw [← Ty.subst_subst] at hv
      exact ih hr (EnvShaped.cons (hv.underCeiling _) he)
  | retUnbound hl =>
    intro T Δ θ hs he
    cases hs with
    | ret hy _ =>
      obtain ⟨v, hv, _⟩ := he.find hy
      rw [hl] at hv
      cases hv
  | aliasUnbound hl =>
    intro T Δ θ hs he
    cases hs with
    | letAlias hy _ _ =>
      obtain ⟨v, hv, _⟩ := he.find hy
      rw [hl] at hv
      cases hv
  | aliasRest hl _ ih =>
    intro T Δ θ hs he
    cases hs with
    | letAlias hy _ hr => exact ih hr (EnvShaped.cons ((he.at hy hl).underCeiling _) he)
  | closureRest _ ih =>
    intro T Δ θ hs he
    cases hs with
    | letClosure hb hends hr =>
      refine ih hr (EnvShaped.cons ?_ he)
      simp only [Ty.subst]
      exact Has.closure he hb hends
  | valNone hno =>
    intro T Δ θ hs he
    cases hs with
    | letVal ht _ =>
      obtain ⟨v, hv⟩ := valueShaped_evalV he ht
      exact hno v hv
  | valRest hv _ ih =>
    intro T Δ θ hs he
    cases hs with
    | letVal ht hr => exact ih hr (EnvShaped.cons (evalV_has he hv ht) he)
  | tryUnbound hl =>
    intro T Δ θ hs he
    cases hs with
    | tryOk hy _ _ =>
      obtain ⟨v, hv, _⟩ := he.find hy
      rw [hl] at hv
      cases hv
  | tryNotResult hl hok herr =>
    intro T Δ θ hs he
    cases hs with
    | tryOk hy _ _ =>
      have hvs := he.at hy hl
      simp only [Ty.subst] at hvs
      rcases Has.result_inv hvs with ⟨w, rfl, _⟩ | ⟨w, rfl⟩
      · exact hok w rfl
      · exact herr w rfl
  | tryType hl hnc =>
    intro T Δ θ hs he
    cases hs with
    | tryOk hy hf _ =>
      have hvs := he.at hy hl
      simp only [Ty.subst] at hvs
      rcases Has.result_inv hvs with ⟨w, hw, hws⟩ | ⟨w, hw⟩
      · cases hw
        exact hnc (Has.conforms (Has.fits (TyFits.subst hf) hws))
      · cases hw
  | tryRest hl _ ih =>
    intro T Δ θ hs he
    cases hs with
    | tryOk hy hf hr =>
      have hvs := he.at hy hl
      simp only [Ty.subst] at hvs
      rcases Has.result_inv hvs with ⟨w, hw, hws⟩ | ⟨w, hw⟩
      · cases hw
        exact ih hr (EnvShaped.cons ((Has.fits (TyFits.subst hf) hws).underCeiling _) he)
      · cases hw
  | matchUnbound hl =>
    intro T Δ θ hs he
    cases hs with
    | matchTag hy _ _ _ =>
      obtain ⟨v, hv, _⟩ := he.find hy
      rw [hl] at hv
      cases hv
  | matchNotTagged hl hnone =>
    intro T Δ θ hs he
    cases hs with
    | matchTag hy ha _ _ => exact Has.tagged (he.at hy hl) ha hnone
  | matchThen hl htag _ ih =>
    intro T Δ θ hs he
    cases hs with
    | matchTag hy ha h₁ _ => exact ih h₁ (EnvShaped.cons (Has.payload (he.at hy hl) htag ha) he)
  | matchElse hl htag hne _ ih =>
    intro T Δ θ hs he
    cases hs with
    | matchTag hy _ _ h₂ => exact ih h₂ (EnvShaped.cons (Has.without (he.at hy hl) htag hne) he)
  | noMatch =>
    intro T Δ θ hs he
    cases hs with
    | noMatch hy hx =>
      obtain ⟨v, _, hvs⟩ := he.find hy
      exact Has.not_exhausted hvs hx
  | seqLeft _ ih => intro T Δ θ hs he; cases hs with | seq h₁ _ => exact ih h₁ he
  | seqRight _ _ ih => intro T Δ θ hs he; cases hs with | seq _ h₂ => exact ih h₂ he
  | choiceLeft _ ih => intro T Δ θ hs he; cases hs with | choice h₁ _ => exact ih h₁ he
  | choiceRight _ ih => intro T Δ θ hs he; cases hs with | choice _ h₂ => exact ih h₂ he
  | loopBody _ ih => intro T Δ θ hs he; cases hs with | loop hb => exact ih hb he
  | loopAgain _ _ ih => intro T Δ θ hs he; exact ih hs he

/-- A whole shaped program, run from nothing, reaches nothing it cannot
do. -/
theorem program_shapes_sound {P T s} (hP : ShapeOk P) (hs : Shaped P T [] s) : ¬ Stuck P [] s :=
  fun h => shaped_not_stuck hP h hs (EnvShaped.nil (θ := fun v => .var v))

end NucleScript
