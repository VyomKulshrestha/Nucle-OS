/-!
# NucleScript's effect rules, proved for a core of the language

A core of NucleScript with the parts its effect rules are about:

* operations with effects and confirmations, sequencing, branches (an `if` or
  a `match`: either side may run), and loops over a pool's files (zero or
  more passes);
* named functions and closures, which take values of any type, closures with
  or without an effect ceiling included; a closure can call itself, and have
  other names;
* closures the checker cannot see into, such as one returned by a function;
* values that hold others: a `Result`, taken apart by `?` and `match`, and an
  enum's variants, taken apart by `match`, which may hold closures under a
  ceiling;
* declared pools, passed to functions concrete or generic over their profile;
* early ends: a `?` that meets an `Err`, or anything that fails, ends the
  function or closure it is in.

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
`match` meeting a value it cannot take. `Interpreter.lean` shows that this
list of failures is complete for the core's rules.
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

/-- A type. A closure's says which ceiling it is under, if any, and the types
of what it takes. A `Result`'s and an enum's list the variants the value may
still be: all of them as declared, fewer in the arms of a `match` after those
that did not match. -/
inductive Ty where
  | fn (k : Option Ceiling) (ps : List Ty)
  | pool (p : PTy)
  /-- `Str`, `DnaFile`, `Void`: values with nothing inside. -/
  | base (b : Name)
  | result (t e : Ty) (rem : List Name)
  | enum (e : Name) (rem : List Name)
  deriving Repr

/-- `Result<t, e>` as written. -/
def Ty.res (t e : Ty) : Ty := .result t e ["Ok", "Err"]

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
  | .fn k _ => .closure k
  | .pool _ => .plain
  | .base _ => .plain
  | .result t e _ => .result t.kind e.kind
  | .enum e _ => .enum e

def Kind.isClosure : Kind → Bool
  | .closure _ => true
  | _ => false

/-- The ceiling a slot of this type puts on a closure bound into it. -/
def Ty.ceiling : Ty → Option Ceiling
  | .fn k _ => k
  | _ => none

def PTy.agree : PTy → PTy → Bool
  | .prof p, .prof q => decide (p = q)
  | _, _ => true

mutual
/-- The same type, as far as a run can tell: it no longer knows what a type
parameter stood for. -/
def Ty.agree : Ty → Ty → Bool
  | .fn k ts, .fn k' ts' => decide (k = k') && agrees ts ts'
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
  /-- What a `store` or `delete` gives back, or a function returning a
  `Result`: a `Result<b, Str>`. The operation or the call itself is the
  statement before. -/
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
  /-- `let x: Fn(...) -> Void [confirm k] = fn(p₁: T₁, ...) -> Void { body }`,
  then `rest`. The closure can call itself: in `body`, `x` is the closure,
  unless a parameter has the name. -/
  | letClosure (x : Name) (k : Option Ceiling) (ps : Params) (body rest : Stmt)
  /-- `let x: T [confirm k] = y`, then `rest`: another name for a value. A
  closure takes on the ceiling its new name has. -/
  | letAlias (x : Name) (k : Option Ceiling) (y : Name) (rest : Stmt)
  /-- A closure the checker cannot see into, such as one returned by a
  function: `body` is what it does, which the rules do not look at. -/
  | letOpaque (x : Name) (k : Option Ceiling) (ps : Params) (body rest : Stmt)
  /-- `x(a₁, ...)`: a call to a closure. `ts` are the types of what it takes,
  as its type gives them; a run checks that the closure it finds has them. -/
  | callClosure (x : Name) (args : List Name) (ts : List Ty)
  /-- `f(a₁, ...)`: `inst` are the profiles the checker inferred for the
  function's type parameters, if it has any. -/
  | callFun (f : Name) (args : List Name) (inst : List (Name × PTy))
  /-- `for f in files of pool { body }`: the body runs zero or more times. -/
  | loop (body : Stmt)
  /-- A `?` meeting an `Err`: the enclosing function or closure returns
  here, and nothing after it in that function or closure runs. -/
  | stop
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

/-- A named function: its parameters and its body. Named functions capture
nothing. -/
structure FunDecl where
  params : Params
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
  | .fn k ts => .fn k (ts.map (Ty.subst θ))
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
own parameters, its body, the environment it captured, and the ceilings of
the slots it was bound into. -/
inductive Val where
  | closure (own : Option Name) (ps : Params) (body : Stmt) (env : List (Name × Val)) (ceilings : List Ceiling)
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
    | .closure own ps body env ks => .closure own ps body env (c :: ks)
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
closure takes, a pool's profile (any pool for a type parameter, which a run
no longer knows), a `Result`'s or an enum's variant. A closure's own ceiling
is the effect rules' business. -/
def Conforms : Ty → Val → Prop
  | .fn _ ts, .closure _ ps _ _ _ => agrees ts ps.types = true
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
  | ok {t e a v} : lookup ρ a = some v → EvalV P ρ (.ok t e a) (.ok v)
  | err {t e a v} : lookup ρ a = some v → EvalV P ρ (.err t e a) (.err v)
  /-- A closure takes on the ceiling the enum names for it. -/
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

/-- `Eval P ρ cs s t b`: in environment `ρ`, under the ceilings `cs` of the
closure calls in progress, `s` can run and perform the events `t`; `b` says
whether it ended early, at a `?` or a failure, so that what follows in the
same function or closure does not run. A call returns normally either way:
what it returned is the value a later `letVal` binds, an `Err` included. -/
inductive Eval (P : Program) : Env → List Ceiling → Stmt → List Event → Bool → Prop
  | opEffect {ρ cs o e} : o.effect = some e →
      Eval P ρ cs (.op o) [⟨e, o.confirmed, cs⟩] false
  /-- An operation without an effect, or one that failed before it had any: a
  file that is not there, a pool that holds none. -/
  | opNothing {ρ cs o} : Eval P ρ cs (.op o) [] false
  /-- The function may fail at any statement it comes to, for a reason the
  rules do not see: a call refused because too many are in progress, a
  statement whose operation did not work, a failure on its way up from a
  function called just before. Nothing in the function can catch it. The
  caller gets it as an `Err`, and may go on or fail in its turn. -/
  | fail {ρ cs s} : Eval P ρ cs s [] true
  | stop {ρ cs} : Eval P ρ cs .stop [] true
  | seq {ρ cs s₁ s₂ t₁ t₂ b} : Eval P ρ cs s₁ t₁ false → Eval P ρ cs s₂ t₂ b →
      Eval P ρ cs (.seq s₁ s₂) (t₁ ++ t₂) b
  | seqStop {ρ cs s₁ s₂ t₁} : Eval P ρ cs s₁ t₁ true → Eval P ρ cs (.seq s₁ s₂) t₁ true
  | choiceLeft {ρ cs s₁ s₂ t b} : Eval P ρ cs s₁ t b → Eval P ρ cs (.choice s₁ s₂) t b
  | choiceRight {ρ cs s₁ s₂ t b} : Eval P ρ cs s₂ t b → Eval P ρ cs (.choice s₁ s₂) t b
  | letClosure {ρ cs x k ps body rest t b} :
      Eval P ((x, .closure (some x) ps body ρ k.toList) :: ρ) cs rest t b →
      Eval P ρ cs (.letClosure x k ps body rest) t b
  | letAlias {ρ cs x k y rest v t b} : lookup ρ y = some v →
      Eval P ((x, v.underCeiling k) :: ρ) cs rest t b → Eval P ρ cs (.letAlias x k y rest) t b
  | letOpaque {ρ cs x k ps body rest t b} :
      Eval P ((x, .closure none ps body ρ k.toList) :: ρ) cs rest t b →
      Eval P ρ cs (.letOpaque x k ps body rest) t b
  /-- The closure runs in the environment it captured, with its own name, if
  it has one, bound to it, and its own parameters to the arguments, each
  taking on its parameter's ceiling. -/
  | callClosure {ρ cs x args ts own ps body ρ' ks ρa t b} :
      lookup ρ x = some (.closure own ps body ρ' ks) → agrees ts ps.types = true →
      ArgsConform ρ ts args → BindArgs ρ ps args ρa →
      Eval P (ρa ++ (selfEnv own (.closure own ps body ρ' ks) ++ ρ')) (ks ++ cs) body t b →
      Eval P ρ cs (.callClosure x args ts) t false
  /-- A function's arguments are checked against its parameters' types. -/
  | callFun {ρ cs f args inst d ρf t b} : P.fns f = some d →
      ArgsConform ρ d.params.types args → BindArgs ρ d.params args ρf →
      Eval P ρf cs d.body t b → Eval P ρ cs (.callFun f args inst) t false
  | loopDone {ρ cs body} : Eval P ρ cs (.loop body) [] false
  | loopStep {ρ cs body t₁ t₂ b} : Eval P ρ cs body t₁ false → Eval P ρ cs (.loop body) t₂ b →
      Eval P ρ cs (.loop body) (t₁ ++ t₂) b
  | loopStop {ρ cs body t} : Eval P ρ cs body t true → Eval P ρ cs (.loop body) t true
  | letVal {ρ cs x ex rest v t b} : EvalV P ρ ex v → Eval P ((x, v) :: ρ) cs rest t b →
      Eval P ρ cs (.letVal x ex rest) t b
  /-- `?` on an `Ok` binds what it holds, checked against the declared type. -/
  | tryOk {ρ cs x ty y rest v t b} : lookup ρ y = some (.ok v) → Conforms ty v →
      Eval P ((x, v.underCeiling ty.ceiling) :: ρ) cs rest t b → Eval P ρ cs (.tryOk x ty y rest) t b
  /-- `?` on an `Err` returns from the function. -/
  | tryErr {ρ cs x ty y rest v} : lookup ρ y = some (.err v) →
      Eval P ρ cs (.tryOk x ty y rest) [] true
  | matchThen {ρ cs y tag z s₁ s₂ v pv t b} : lookup ρ y = some v → v.tagOf = some (tag, pv) →
      Eval P ((z, pv) :: ρ) cs s₁ t b → Eval P ρ cs (.matchTag y tag z s₁ s₂) t b
  /-- The arms after this one see `y` again, a value that is not `tag`. -/
  | matchElse {ρ cs y tag z s₁ s₂ v tag' pv t b} : lookup ρ y = some v →
      v.tagOf = some (tag', pv) → tag' ≠ tag →
      Eval P ((y, v) :: ρ) cs s₂ t b → Eval P ρ cs (.matchTag y tag z s₁ s₂) t b

/-! ## A run so far

`Eval` holds only of a run that ended. A function that deletes a file and
calls itself never ends, so nothing said about its `Eval`s says anything
about what it deleted. `Run` has the same rules and one more: a run may be
cut before any statement it comes to. -/

/-- How a run stands: it ended, early or not as in `Eval`, or it was cut with
more to do. -/
inductive Status where
  | ended (b : Bool)
  | cut
  deriving DecidableEq, Repr

/-- How a call stands, given how the body it runs does: a body that ended
early still returns to the caller. -/
def Status.ofCall : Status → Status
  | .ended _ => .ended false
  | .cut => .cut

/-- `Run P ρ cs s n t st`: in environment `ρ`, under the ceilings `cs` of the
closure calls in progress, `s` can begin `n` statements, itself and those it
runs, performing the events `t`, and then stand as `st` says. The count is
what gives "still running" a meaning: a statement that can do nothing has no
`Run` that begins it and is then cut. -/
inductive Run (P : Program) : Env → List Ceiling → Stmt → Nat → List Event → Status → Prop
  | cut {ρ cs s} : Run P ρ cs s 0 [] .cut
  | opEffect {ρ cs o e} : o.effect = some e →
      Run P ρ cs (.op o) 1 [⟨e, o.confirmed, cs⟩] (.ended false)
  | opNothing {ρ cs o} : Run P ρ cs (.op o) 1 [] (.ended false)
  | fail {ρ cs s} : Run P ρ cs s 1 [] (.ended true)
  | stop {ρ cs} : Run P ρ cs .stop 1 [] (.ended true)
  | seq {ρ cs s₁ s₂ n₁ n₂ t₁ t₂ st} : Run P ρ cs s₁ n₁ t₁ (.ended false) → Run P ρ cs s₂ n₂ t₂ st →
      Run P ρ cs (.seq s₁ s₂) (n₁ + n₂ + 1) (t₁ ++ t₂) st
  /-- The first statement ended early, or the run was cut inside it. -/
  | seqStop {ρ cs s₁ s₂ n t st} : Run P ρ cs s₁ n t st → st ≠ .ended false →
      Run P ρ cs (.seq s₁ s₂) (n + 1) t st
  | choiceLeft {ρ cs s₁ s₂ n t st} : Run P ρ cs s₁ n t st → Run P ρ cs (.choice s₁ s₂) (n + 1) t st
  | choiceRight {ρ cs s₁ s₂ n t st} : Run P ρ cs s₂ n t st → Run P ρ cs (.choice s₁ s₂) (n + 1) t st
  | letClosure {ρ cs x k ps body rest n t st} :
      Run P ((x, .closure (some x) ps body ρ k.toList) :: ρ) cs rest n t st →
      Run P ρ cs (.letClosure x k ps body rest) (n + 1) t st
  | letAlias {ρ cs x k y rest v n t st} : lookup ρ y = some v →
      Run P ((x, v.underCeiling k) :: ρ) cs rest n t st → Run P ρ cs (.letAlias x k y rest) (n + 1) t st
  | letOpaque {ρ cs x k ps body rest n t st} :
      Run P ((x, .closure none ps body ρ k.toList) :: ρ) cs rest n t st →
      Run P ρ cs (.letOpaque x k ps body rest) (n + 1) t st
  | callClosure {ρ cs x args ts own ps body ρ' ks ρa n t st} :
      lookup ρ x = some (.closure own ps body ρ' ks) → agrees ts ps.types = true →
      ArgsConform ρ ts args → BindArgs ρ ps args ρa →
      Run P (ρa ++ (selfEnv own (.closure own ps body ρ' ks) ++ ρ')) (ks ++ cs) body n t st →
      Run P ρ cs (.callClosure x args ts) (n + 1) t st.ofCall
  | callFun {ρ cs f args inst d ρf n t st} : P.fns f = some d →
      ArgsConform ρ d.params.types args → BindArgs ρ d.params args ρf →
      Run P ρf cs d.body n t st → Run P ρ cs (.callFun f args inst) (n + 1) t st.ofCall
  | loopDone {ρ cs body} : Run P ρ cs (.loop body) 1 [] (.ended false)
  | loopStep {ρ cs body n₁ n₂ t₁ t₂ st} : Run P ρ cs body n₁ t₁ (.ended false) →
      Run P ρ cs (.loop body) n₂ t₂ st → Run P ρ cs (.loop body) (n₁ + n₂ + 1) (t₁ ++ t₂) st
  | loopStop {ρ cs body n t st} : Run P ρ cs body n t st → st ≠ .ended false →
      Run P ρ cs (.loop body) (n + 1) t st
  | letVal {ρ cs x ex rest v n t st} : EvalV P ρ ex v → Run P ((x, v) :: ρ) cs rest n t st →
      Run P ρ cs (.letVal x ex rest) (n + 1) t st
  | tryOk {ρ cs x ty y rest v n t st} : lookup ρ y = some (.ok v) → Conforms ty v →
      Run P ((x, v.underCeiling ty.ceiling) :: ρ) cs rest n t st → Run P ρ cs (.tryOk x ty y rest) (n + 1) t st
  | tryErr {ρ cs x ty y rest v} : lookup ρ y = some (.err v) →
      Run P ρ cs (.tryOk x ty y rest) 1 [] (.ended true)
  | matchThen {ρ cs y tag z s₁ s₂ v pv n t st} : lookup ρ y = some v → v.tagOf = some (tag, pv) →
      Run P ((z, pv) :: ρ) cs s₁ n t st → Run P ρ cs (.matchTag y tag z s₁ s₂) (n + 1) t st
  | matchElse {ρ cs y tag z s₁ s₂ v tag' pv n t st} : lookup ρ y = some v →
      v.tagOf = some (tag', pv) → tag' ≠ tag →
      Run P ((y, v) :: ρ) cs s₂ n t st → Run P ρ cs (.matchTag y tag z s₁ s₂) (n + 1) t st

/-- Every run that ended is a `Run`, so whatever holds of each `Run` holds
of each `Eval`. -/
theorem Eval.run {P ρ cs s t b} (h : Eval P ρ cs s t b) : ∃ n, Run P ρ cs s n t (.ended b) := by
  induction h with
  | opEffect he => exact ⟨_, .opEffect he⟩
  | opNothing => exact ⟨_, .opNothing⟩
  | fail => exact ⟨_, .fail⟩
  | stop => exact ⟨_, .stop⟩
  | seq _ _ ih₁ ih₂ =>
    obtain ⟨_, h₁⟩ := ih₁
    obtain ⟨_, h₂⟩ := ih₂
    exact ⟨_, .seq h₁ h₂⟩
  | seqStop _ ih =>
    obtain ⟨_, h⟩ := ih
    exact ⟨_, .seqStop h (by decide)⟩
  | choiceLeft _ ih =>
    obtain ⟨_, h⟩ := ih
    exact ⟨_, .choiceLeft h⟩
  | choiceRight _ ih =>
    obtain ⟨_, h⟩ := ih
    exact ⟨_, .choiceRight h⟩
  | letClosure _ ih =>
    obtain ⟨_, h⟩ := ih
    exact ⟨_, .letClosure h⟩
  | letAlias hl _ ih =>
    obtain ⟨_, h⟩ := ih
    exact ⟨_, .letAlias hl h⟩
  | letOpaque _ ih =>
    obtain ⟨_, h⟩ := ih
    exact ⟨_, .letOpaque h⟩
  | callClosure hl hpks hconf hbind _ ih =>
    obtain ⟨_, h⟩ := ih
    exact ⟨_, .callClosure hl hpks hconf hbind h⟩
  | callFun hf hconf hbind _ ih =>
    obtain ⟨_, h⟩ := ih
    exact ⟨_, .callFun hf hconf hbind h⟩
  | loopDone => exact ⟨_, .loopDone⟩
  | loopStep _ _ ih₁ ih₂ =>
    obtain ⟨_, h₁⟩ := ih₁
    obtain ⟨_, h₂⟩ := ih₂
    exact ⟨_, .loopStep h₁ h₂⟩
  | loopStop _ ih =>
    obtain ⟨_, h⟩ := ih
    exact ⟨_, .loopStop h (by decide)⟩
  | letVal hv _ ih =>
    obtain ⟨_, h⟩ := ih
    exact ⟨_, .letVal hv h⟩
  | tryOk hl hc _ ih =>
    obtain ⟨_, h⟩ := ih
    exact ⟨_, .tryOk hl hc h⟩
  | tryErr hl => exact ⟨_, .tryErr hl⟩
  | matchThen hl ht _ ih =>
    obtain ⟨_, h⟩ := ih
    exact ⟨_, .matchThen hl ht h⟩
  | matchElse hl ht hne _ ih =>
    obtain ⟨_, h⟩ := ih
    exact ⟨_, .matchElse hl ht hne h⟩

theorem Run.eval_of {P ρ cs s n t st} (h : Run P ρ cs s n t st) :
    ∀ b, st = .ended b → Eval P ρ cs s t b := by
  induction h with
  | cut => intro b hb; cases hb
  | opEffect he => intro b hb; cases hb; exact .opEffect he
  | opNothing => intro b hb; cases hb; exact .opNothing
  | fail => intro b hb; cases hb; exact .fail
  | stop => intro b hb; cases hb; exact .stop
  | seq _ _ ih₁ ih₂ => intro b hb; exact .seq (ih₁ false rfl) (ih₂ b hb)
  | seqStop _ hne ih =>
    intro b hb
    cases b with
    | false => exact absurd hb hne
    | true => exact .seqStop (ih true hb)
  | choiceLeft _ ih => intro b hb; exact .choiceLeft (ih b hb)
  | choiceRight _ ih => intro b hb; exact .choiceRight (ih b hb)
  | letClosure _ ih => intro b hb; exact .letClosure (ih b hb)
  | letAlias hl _ ih => intro b hb; exact .letAlias hl (ih b hb)
  | letOpaque _ ih => intro b hb; exact .letOpaque (ih b hb)
  | @callClosure _ _ _ _ _ _ _ _ _ _ _ _ _ st hl hpks hconf hbind _ ih =>
    intro b hb
    cases st with
    | cut => cases hb
    | ended b' => cases hb; exact .callClosure hl hpks hconf hbind (ih b' rfl)
  | @callFun _ _ _ _ _ _ _ _ _ st hf hconf hbind _ ih =>
    intro b hb
    cases st with
    | cut => cases hb
    | ended b' => cases hb; exact .callFun hf hconf hbind (ih b' rfl)
  | loopDone => intro b hb; cases hb; exact .loopDone
  | loopStep _ _ ih₁ ih₂ => intro b hb; exact .loopStep (ih₁ false rfl) (ih₂ b hb)
  | loopStop _ hne ih =>
    intro b hb
    cases b with
    | false => exact absurd hb hne
    | true => exact .loopStop (ih true hb)
  | letVal hv _ ih => intro b hb; exact .letVal hv (ih b hb)
  | tryOk hl hc _ ih => intro b hb; exact .tryOk hl hc (ih b hb)
  | tryErr hl => intro b hb; cases hb; exact .tryErr hl
  | matchThen hl ht _ ih => intro b hb; exact .matchThen hl ht (ih b hb)
  | matchElse hl ht hne _ ih => intro b hb; exact .matchElse hl ht hne (ih b hb)

/-- `Eval` is exactly a `Run` that ended: `Run` adds the cut runs and
nothing else. -/
theorem eval_iff_run {P ρ cs s t b} : Eval P ρ cs s t b ↔ ∃ n, Run P ρ cs s n t (.ended b) :=
  ⟨Eval.run, fun ⟨_, h⟩ => h.eval_of b rfl⟩

/-- Whatever events a run has performed, each prefix of them is what some run
of the same statement performed, ended or cut, beginning no more
statements. -/
theorem Run.of_prefix {P ρ cs s n t st} (h : Run P ρ cs s n t st) :
    ∀ {t₁ t₂}, t = t₁ ++ t₂ → ∃ m st', m ≤ n ∧ Run P ρ cs s m t₁ st' := by
  have one : ∀ {ρ cs s n ev st}, Run P ρ cs s n [ev] st → ∀ {t₁ t₂}, [ev] = t₁ ++ t₂ →
      ∃ m st', m ≤ n ∧ Run P ρ cs s m t₁ st' := by
    intro ρ cs s n ev st h t₁ t₂ ht
    cases t₁ with
    | nil => exact ⟨0, _, Nat.zero_le _, .cut⟩
    | cons e t₁ =>
      cases t₁ with
      | nil =>
        cases ht
        exact ⟨n, _, Nat.le_refl _, h⟩
      | cons _ _ => cases ht
  have none : ∀ {ρ cs s n t₁ t₂}, ([] : List Event) = t₁ ++ t₂ →
      ∃ m st', m ≤ n ∧ Run P ρ cs s m t₁ st' := by
    intro ρ cs s n t₁ t₂ ht
    cases t₁ with
    | nil => exact ⟨0, _, Nat.zero_le _, .cut⟩
    | cons _ _ => cases ht
  -- Two statements in a row: the prefix ends inside the first, or takes all
  -- of it and a prefix of the second.
  have two : ∀ {ρ cs s₁ s₂ s n₁ n₂ ta tb},
      (∀ {t₁ t₂}, ta = t₁ ++ t₂ → ∃ m st', m ≤ n₁ ∧ Run P ρ cs s₁ m t₁ st') →
      (∀ {t₁ t₂}, tb = t₁ ++ t₂ → ∃ m st', m ≤ n₂ ∧ Run P ρ cs s₂ m t₁ st') →
      Run P ρ cs s₁ n₁ ta (.ended false) →
      (∀ {m₁ m₂ u₁ u₂ st}, Run P ρ cs s₁ m₁ u₁ (.ended false) → Run P ρ cs s₂ m₂ u₂ st →
        Run P ρ cs s (m₁ + m₂ + 1) (u₁ ++ u₂) st) →
      (∀ {m u st}, Run P ρ cs s₁ m u st → st ≠ .ended false → Run P ρ cs s (m + 1) u st) →
      ∀ {t₁ t₂}, ta ++ tb = t₁ ++ t₂ → ∃ m st', m ≤ n₁ + n₂ + 1 ∧ Run P ρ cs s m t₁ st' := by
    intro ρ cs s₁ s₂ s n₁ n₂ ta tb ih₁ ih₂ h₁ hseq hstop t₁ t₂ ht
    rcases List.append_eq_append_iff.mp ht with ⟨u, hu, hu'⟩ | ⟨u, hu, _⟩
    · obtain ⟨m, st', hm, hr⟩ := ih₂ hu'
      subst hu
      exact ⟨_, _, by omega, hseq h₁ hr⟩
    · obtain ⟨m, st', hm, hr⟩ := ih₁ hu
      by_cases hst : st' = .ended false
      · subst hst
        have := hseq hr .cut
        rw [List.append_nil] at this
        exact ⟨_, _, by omega, this⟩
      · exact ⟨_, _, by omega, hstop hr hst⟩
  induction h with
  | cut => exact none
  | opEffect he => exact one (.opEffect he)
  | opNothing => exact none
  | fail => exact none
  | stop => exact none
  | seq h₁ _ ih₁ ih₂ => exact two ih₁ ih₂ h₁ .seq .seqStop
  | @seqStop _ _ _ s₂ _ _ _ _ _ ih =>
    intro t₁ t₂ ht
    obtain ⟨m, st', hm, hr⟩ := ih ht
    by_cases hst : st' = .ended false
    · subst hst
      -- The first statement could end here; the run is cut before the
      -- second.
      have := Run.seq (s₂ := s₂) hr .cut
      rw [List.append_nil] at this
      exact ⟨_, _, Nat.succ_le_succ hm, this⟩
    · exact ⟨_, _, Nat.succ_le_succ hm, .seqStop hr hst⟩
  | choiceLeft _ ih =>
    intro t₁ t₂ ht
    obtain ⟨m, st', hm, hr⟩ := ih ht
    exact ⟨_, _, Nat.succ_le_succ hm, .choiceLeft hr⟩
  | choiceRight _ ih =>
    intro t₁ t₂ ht
    obtain ⟨m, st', hm, hr⟩ := ih ht
    exact ⟨_, _, Nat.succ_le_succ hm, .choiceRight hr⟩
  | letClosure _ ih =>
    intro t₁ t₂ ht
    obtain ⟨m, st', hm, hr⟩ := ih ht
    exact ⟨_, _, Nat.succ_le_succ hm, .letClosure hr⟩
  | letAlias hl _ ih =>
    intro t₁ t₂ ht
    obtain ⟨m, st', hm, hr⟩ := ih ht
    exact ⟨_, _, Nat.succ_le_succ hm, .letAlias hl hr⟩
  | letOpaque _ ih =>
    intro t₁ t₂ ht
    obtain ⟨m, st', hm, hr⟩ := ih ht
    exact ⟨_, _, Nat.succ_le_succ hm, .letOpaque hr⟩
  | callClosure hl hpks hconf hbind _ ih =>
    intro t₁ t₂ ht
    obtain ⟨m, st', hm, hr⟩ := ih ht
    exact ⟨_, _, Nat.succ_le_succ hm, .callClosure hl hpks hconf hbind hr⟩
  | callFun hf hconf hbind _ ih =>
    intro t₁ t₂ ht
    obtain ⟨m, st', hm, hr⟩ := ih ht
    exact ⟨_, _, Nat.succ_le_succ hm, .callFun hf hconf hbind hr⟩
  | loopDone => exact none
  | loopStep h₁ _ ih₁ ih₂ => exact two ih₁ ih₂ h₁ .loopStep .loopStop
  | loopStop _ _ ih =>
    intro t₁ t₂ ht
    obtain ⟨m, st', hm, hr⟩ := ih ht
    by_cases hst : st' = .ended false
    · subst hst
      have := Run.loopStep hr .cut
      rw [List.append_nil] at this
      exact ⟨_, _, Nat.succ_le_succ hm, this⟩
    · exact ⟨_, _, Nat.succ_le_succ hm, .loopStop hr hst⟩
  | letVal hv _ ih =>
    intro t₁ t₂ ht
    obtain ⟨m, st', hm, hr⟩ := ih ht
    exact ⟨_, _, Nat.succ_le_succ hm, .letVal hv hr⟩
  | tryOk hl hc _ ih =>
    intro t₁ t₂ ht
    obtain ⟨m, st', hm, hr⟩ := ih ht
    exact ⟨_, _, Nat.succ_le_succ hm, .tryOk hl hc hr⟩
  | tryErr _ => exact none
  | matchThen hl htag _ ih =>
    intro t₁ t₂ ht
    obtain ⟨m, st', hm, hr⟩ := ih ht
    exact ⟨_, _, Nat.succ_le_succ hm, .matchThen hl htag hr⟩
  | matchElse hl htag hne _ ih =>
    intro t₁ t₂ ht
    obtain ⟨m, st', hm, hr⟩ := ih ht
    exact ⟨_, _, Nat.succ_le_succ hm, .matchElse hl htag hne hr⟩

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

/-- `Typed P Φ Γ s R U`: `s` may have the effects `R` and run the closures
of the parameters `U`. `Φ f` is the effect of calling `f`, its own body's
`R`. -/
inductive Typed (P : Program) (Φ : Name → Effs) : Ctx → Stmt → Effs → List Param → Prop
  | op {Γ o} : Typed P Φ Γ (.op o) o.effs []
  | seq {Γ s₁ s₂ R₁ R₂ U₁ U₂} : Typed P Φ Γ s₁ R₁ U₁ → Typed P Φ Γ s₂ R₂ U₂ →
      Typed P Φ Γ (.seq s₁ s₂) (Effs.union R₁ R₂) (U₁ ++ U₂)
  | choice {Γ s₁ s₂ R₁ R₂ U₁ U₂} : Typed P Φ Γ s₁ R₁ U₁ → Typed P Φ Γ s₂ R₂ U₂ →
      Typed P Φ Γ (.choice s₁ s₂) (Effs.union R₁ R₂) (U₁ ++ U₂)
  /-- The closure does what its body does, `Rs` and `Us`, where a call to
  itself in the body does that too. Its parameters get a number of their
  own, `i`. -/
  | letClosure {Γ x k ps body rest i Rb Ub Rs Us R U} : Fresh (owns i ps) Γ →
      Typed P Φ (paramCtx i ps ++ (selfCtx (some x) (.known Rs Us (owns i ps)) ++ Γ)) body Rb Ub →
      Effs.Sub Rb Rs → (∀ q, q ∈ Ub → q ∈ Us) → Fits k Rs Us →
      Typed P Φ ((x, .known Rs Us (owns i ps)) :: Γ) rest R U →
      Typed P Φ Γ (.letClosure x k ps body rest) R U
  | letAlias {Γ x k y rest b R U} : lookup Γ y = some b → Fits k b.R b.U →
      Typed P Φ ((x, b) :: Γ) rest R U → Typed P Φ Γ (.letAlias x k y rest) R U
  | letOpaque {Γ x k ps body rest i Rb Ub R U} : Fresh (owns i ps) Γ →
      Typed P Φ (paramCtx i ps ++ Γ) body Rb Ub → Fits k Rb Ub →
      Typed P Φ ((x, ofKind (.closure k)) :: Γ) rest R U →
      Typed P Φ Γ (.letOpaque x k ps body rest) R U
  /-- A call may do what the closure does, and what the closures passed to
  it do if it may call them. -/
  | callClosure {Γ x args ts b R U} : lookup Γ x = some b → ArgsOk Γ b.addsAll ts args R U →
      Typed P Φ Γ (.callClosure x args ts) (Effs.union b.R (argEffs b R)) (b.outer ++ argUses b U)
  | callFun {Γ f args inst d R U} : P.fns f = some d → ArgsOk Γ false d.params.types args R U →
      Typed P Φ Γ (.callFun f args inst) (Effs.union (Φ f) R) U
  /-- A loop may do whatever its body does, any number of times. -/
  | loop {Γ body R U} : Typed P Φ Γ body R U → Typed P Φ Γ (.loop body) R U
  | stop {Γ} : Typed P Φ Γ .stop Effs.none []
  | letVal {Γ x ex rest R U} : ValueOk P Γ ex → Typed P Φ ((x, .data ex.kind) :: Γ) rest R U →
      Typed P Φ Γ (.letVal x ex rest) R U
  /-- What `?` takes out is held to the ceiling of the type it is given, and
  stands for what it was. -/
  | tryOk {Γ x ty y rest b R U} : lookup Γ y = some b →
      Fits ty.ceiling (b.payload P "Ok").R (b.payload P "Ok").U →
      Typed P Φ ((x, b.payload P "Ok") :: Γ) rest R U → Typed P Φ Γ (.tryOk x ty y rest) R U
  /-- The arm or the arms after it may run. -/
  | matchTag {Γ y tag z s₁ s₂ b R₁ R₂ U₁ U₂} : lookup Γ y = some b →
      Typed P Φ ((z, b.payload P tag) :: Γ) s₁ R₁ U₁ → Typed P Φ ((y, b) :: Γ) s₂ R₂ U₂ →
      Typed P Φ Γ (.matchTag y tag z s₁ s₂) (Effs.union R₁ R₂) (U₁ ++ U₂)
  | noMatch {Γ y} : Typed P Φ Γ (.noMatch y) Effs.none []

/-- Every function's body is accepted, with its effect within its
signature. -/
def ProgramOk (P : Program) (Φ : Name → Effs) : Prop :=
  ∀ f d, P.fns f = some d → ∃ R U, Typed P Φ (paramCtx 0 d.params) d.body R U ∧ Effs.Sub R (Φ f)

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
  | closure {B o Γ σ own i ps body env ks Rb Ub R U} :
      Fresh (owns i ps) Γ →
      Typed P Φ (paramCtx i ps ++ (selfCtx own (.known R U (owns i ps)) ++ Γ)) body Rb Ub →
      Effs.Sub Rb R → (∀ q, q ∈ Ub → q ∈ U) → EnvOk P Φ Γ env σ →
      Effs.Sub (Effs.union R (bigU σ (outerOf U (owns i ps)))) B →
      (o = false → ∀ q, q ∈ U → q ∉ owns i ps) →
      (∀ c, c ∈ ks → (∀ q, q ∈ U → q ∉ owns i ps) ∧ Effs.Sub (Effs.union R (bigU σ U)) c.allows) →
      ValOk P Φ (.runs B o) (.closure own ps body env ks)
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
    | closure own ps body env ks =>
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
  | fn k ts => simpa [Ty.kind, Ty.ceiling] using h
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
    | ok ha => exact ValOk.ok (ha.value fun _ hb => henv.at hl hb).1
  | err hl =>
    cases hex with
    | err ha => exact ValOk.err (ha.value fun _ hb => henv.at hl hb).1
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
  | .fn k ts, u, h => by
    cases u with
    | fn k' ts' =>
      simp only [Ty.agree, Bool.and_eq_true, decide_eq_true_eq] at h
      simp only [Ty.kind, h.1]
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
  | .fn k ts => by simp only [Ty.agree, decide_true, agrees_refl ts, Bool.and_self]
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

/-- Every event a statement has performed, whether or not its run ended, is
within its rules' effects (with the parameters' closures bounded by `σ`) and
allowed by every ceiling in force that the statement itself did not
inherit. -/
theorem run_sound {P Φ} (hP : ProgramOk P Φ) :
    ∀ {ρ cs s n t st}, Run P ρ cs s n t st →
    ∀ {Γ R U σ}, Typed P Φ Γ s R U → EnvOk P Φ Γ ρ σ →
    ∀ ev, ev ∈ t →
      (Effs.union R (bigU σ U)) ev.effect ∧ (∀ c, c ∈ ev.ceilings → c ∈ cs ∨ c.allows ev.effect) := by
  intro ρ cs s n t st h
  -- One of two statements ran: what it did is within what both may do.
  have left : ∀ {R₁ R₂ : Effs} {U₁ U₂ σ e}, Effs.union R₁ (bigU σ U₁) e →
      Effs.union (Effs.union R₁ R₂) (bigU σ (U₁ ++ U₂)) e := by
    intro R₁ R₂ U₁ U₂ σ e he
    rcases he with hR | hU
    · exact Or.inl (Or.inl hR)
    · exact Or.inr (bigU_append_left σ _ _ _ hU)
  have right : ∀ {R₁ R₂ : Effs} {U₁ U₂ σ e}, Effs.union R₂ (bigU σ U₂) e →
      Effs.union (Effs.union R₁ R₂) (bigU σ (U₁ ++ U₂)) e := by
    intro R₁ R₂ U₁ U₂ σ e he
    rcases he with hR | hU
    · exact Or.inl (Or.inr hR)
    · exact Or.inr (bigU_append_right σ _ _ _ hU)
  induction h with
  | cut => intro _ _ _ _ _ _ ev hev; cases hev
  | stop => intro _ _ _ _ _ _ ev hev; cases hev
  | opNothing => intro _ _ _ _ _ _ ev hev; cases hev
  | fail => intro _ _ _ _ _ _ ev hev; cases hev
  | loopDone => intro _ _ _ _ _ _ ev hev; cases hev
  | tryErr _ => intro _ _ _ _ _ _ ev hev; cases hev
  | seqStop _ _ ih =>
    intro Γ R U σ ht henv ev hev
    cases ht with
    | seq h₁ _ =>
      obtain ⟨he, hc⟩ := ih h₁ henv ev hev
      exact ⟨left he, hc⟩
  | loopStep _ _ ih₁ ih₂ =>
    intro Γ R U σ ht henv ev hev
    rcases List.mem_append.mp hev with hev | hev
    · cases ht with
      | loop hb => exact ih₁ hb henv ev hev
    · exact ih₂ ht henv ev hev
  | loopStop _ _ ih =>
    intro Γ R U σ ht henv ev hev
    cases ht with
    | loop hb => exact ih hb henv ev hev
  | opEffect he =>
    intro Γ R U σ ht _ ev hev
    cases ht
    rw [List.mem_singleton] at hev
    subst hev
    exact ⟨Or.inl he, fun c hc => Or.inl hc⟩
  | seq _ _ ih₁ ih₂ =>
    intro Γ R U σ ht henv ev hev
    cases ht with
    | seq h₁ h₂ =>
      rcases List.mem_append.mp hev with hev | hev
      · obtain ⟨he, hc⟩ := ih₁ h₁ henv ev hev
        exact ⟨left he, hc⟩
      · obtain ⟨he, hc⟩ := ih₂ h₂ henv ev hev
        exact ⟨right he, hc⟩
  | choiceLeft _ ih =>
    intro Γ R U σ ht henv ev hev
    cases ht with
    | choice h₁ _ =>
      obtain ⟨he, hc⟩ := ih h₁ henv ev hev
      exact ⟨left he, hc⟩
  | choiceRight _ ih =>
    intro Γ R U σ ht henv ev hev
    cases ht with
    | choice _ h₂ =>
      obtain ⟨he, hc⟩ := ih h₂ henv ev hev
      exact ⟨right he, hc⟩
  | letClosure _ ih =>
    intro Γ R U σ ht henv ev hev
    cases ht with
    | letClosure hf hb hR hU hfit hr =>
      refine ih hr (EnvOk.cons ?_ henv) ev hev
      refine ValOk.closure hf hb hR hU henv (Effs.Sub.refl _) (fun h => callsOwn_false h) ?_
      intro c hc
      obtain ⟨hU, hR⟩ := hfit c (mem_toList hc)
      exact ⟨fun q hq => (by rw [hU] at hq; cases hq), fits_sem hU hR⟩
  | letAlias hl _ ih =>
    intro Γ R U σ ht henv ev hev
    cases ht with
    | letAlias hlb hfit hr => exact ih hr (EnvOk.cons ((henv.at hl hlb).underCeiling hfit) henv) ev hev
  | @letOpaque ρ cs x k ps body rest n t st _ ih =>
    intro Γ R U σ ht henv ev hev
    cases ht with
    | letOpaque hf hb hfit hr =>
      refine ih hr (EnvOk.cons (ofKind_ok ?_) henv) ev hev
      cases k with
      | none =>
        exact ValOk.closure (own := none) hf hb (Effs.Sub.refl _) (fun _ h => h) henv (fun _ _ => trivial)
          (fun h => by cases h) (fun _ h => by cases h)
      | some c =>
        obtain ⟨hU, hR⟩ := hfit c rfl
        subst hU
        refine ValOk.closure (own := none) hf hb (Effs.Sub.refl _) (fun _ h => h) henv ?_
          (fun _ _ hq => by cases hq) ?_
        · intro e he
          rcases he with h₁ | ⟨q, hq, _⟩
          · exact hR e h₁
          · simp [outerOf] at hq
        · intro c' hc'
          cases mem_toList hc'
          exact ⟨fun _ hq => (by cases hq), fits_sem rfl hR⟩
  | @callClosure ρ cs x args ts own ps body ρ' ks ρa n t st hl hts _ hbind _ ih =>
    intro Γ R U σ ht henv ev hev
    cases ht with
    | @callClosure _ _ _ _ bx Ra Ua hlb hargs =>
      have hv := henv.at hl hlb
      have hcl : bx.isClosure = true := by
        cases bx with
        | known => rfl
        | param => rfl
        | data k => cases hv
      rw [claim_of_isClosure hcl] at hv
      cases hv with
      | @closure _ _ Γc σc _ i _ _ _ _ Rb Ub Rs Us hfresh htb hR hU henvc hbound hown hceil =>
        -- The closure's own parameters hold the arguments; everything it
        -- captured keeps its meaning, since nothing in it uses a parameter
        -- with their number.
        obtain ⟨σ'', hin, hout⟩ : ∃ σ'' : Param → Effs,
            (∀ q, q ∈ owns i ps → σ'' q = Effs.union Ra (bigU σ Ua)) ∧
            (∀ q, q ∉ owns i ps → σ'' q = σc q) :=
          ⟨fun q => if q ∈ owns i ps then Effs.union Ra (bigU σ Ua) else σc q,
            fun q h => by simp [h], fun q h => by simp [h]⟩
        have henva : EnvOk P Φ (paramCtx i ps) ρa σ'' := by
          refine bindArgs_ok henv hbind ?_ hargs hts (Effs.Sub.refl _)
          intro p hp
          rw [hin p hp]
          exact Effs.Sub.refl _
        have henvc' : EnvOk P Φ Γc ρ' σ'' :=
          henvc.congr (fun y b' hyb q hq => hout q (hfresh y b' hyb q hq))
        -- Its own name, if it has one, holds the closure itself.
        have hself : EnvOk P Φ (selfCtx own (.known Rs Us (owns i ps)) ++ Γc)
            (selfEnv own (.closure own ps body ρ' ks) ++ ρ') σ'' := by
          refine EnvOk.append henvc' ?_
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
        obtain ⟨he, hc⟩ := ih htb (EnvOk.append hself henva) ev hev
        have he : Effs.union Rs (bigU σ'' Us) ev.effect := by
          rcases he with h₁ | h₂
          · exact Or.inl (hR _ h₁)
          · exact Or.inr (bigU_mono hU _ h₂)
        have lift : ∀ e, Effs.union Rs (bigU σc (outerOf Us (owns i ps))) e →
            Effs.union (Effs.union bx.R (argEffs bx Ra)) (bigU σ (bx.outer ++ argUses bx Ua)) e := by
          intro e h'
          rcases hbound e h' with hR | hU
          · exact Or.inl (Or.inl hR)
          · exact Or.inr (bigU_append_left σ _ _ e hU)
        refine ⟨?_, ?_⟩
        · rcases he with hR | ⟨q, hq, hqe⟩
          · exact lift _ (Or.inl hR)
          · by_cases hqp : q ∈ owns i ps
            · -- A use of its own parameter: the callee may call its
              -- arguments, so the call counts them.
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
  | @callFun ρ cs f args inst d ρf n t st hf _ hbind _ ih =>
    intro Γ R U σ ht henv ev hev
    cases ht with
    | @callFun _ _ _ _ _ Ra _ hf' hargs =>
      rw [hf] at hf'
      cases hf'
      obtain ⟨Rb, Ub, htb, hsig⟩ := hP f d hf
      have henvf := bindArgs_ok (i := 0) (σ'' := fun _ => Effs.union Ra (bigU σ U)) henv hbind
        (fun _ _ => Effs.Sub.refl _) hargs (agrees_refl _) (Effs.Sub.refl _)
      obtain ⟨he, hc⟩ := ih htb henvf ev hev
      refine ⟨?_, hc⟩
      rcases he with hR | hU
      · exact Or.inl (Or.inl (hsig _ hR))
      · rcases bigU_const _ Ub _ hU with hR' | hU'
        · exact Or.inl (Or.inr hR')
        · exact Or.inr hU'
  | letVal hv _ ih =>
    intro Γ R U σ ht henv ev hev
    cases ht with
    | letVal hex hr => exact ih hr (EnvOk.cons (evalV_ok henv hex hv) henv) ev hev
  | tryOk hl _ _ ih =>
    intro Γ R U σ ht henv ev hev
    cases ht with
    | tryOk hlb hfit hr =>
      have hv := (henv.at hl hlb).payload (σ' := σ) (tag := "Ok") rfl
      exact ih hr (EnvOk.cons (hv.underCeiling hfit) henv) ev hev
  | matchThen hl htag _ ih =>
    intro Γ R U σ ht henv ev hev
    cases ht with
    | matchTag hlb h₁ _ =>
      obtain ⟨he, hc⟩ := ih h₁ (EnvOk.cons ((henv.at hl hlb).payload htag) henv) ev hev
      exact ⟨left he, hc⟩
  | matchElse hl _ _ _ ih =>
    intro Γ R U σ ht henv ev hev
    cases ht with
    | matchTag hlb _ h₂ =>
      obtain ⟨he, hc⟩ := ih h₂ (EnvOk.cons (henv.at hl hlb) henv) ev hev
      exact ⟨right he, hc⟩

/-! ## For a whole program

The theorems hold of a program's `Run`s, ended or cut, and so of its `Eval`s
(`Eval.run`). -/

/-- A whole program, a statement run from nothing under no ceilings, has at
any point performed only effects its rules report. -/
theorem program_effects_sound {P Φ s n t st R U} (hP : ProgramOk P Φ)
    (h : Run P [] [] s n t st) (ht : Typed P Φ [] s R U) :
    ∀ ev, ev ∈ t → R ev.effect := by
  intro ev hev
  rcases (run_sound hP h ht (EnvOk.nil (σ := fun _ => Effs.none)) ev hev).1 with hR | hU
  · exact hR
  · obtain ⟨_, _, hn⟩ := hU
    exact False.elim hn

/-- Every operation a whole program has performed at any point is allowed by
every ceiling of the closure calls it ran inside. -/
theorem program_ceilings_sound {P Φ s n t st R U} (hP : ProgramOk P Φ)
    (h : Run P [] [] s n t st) (ht : Typed P Φ [] s R U) :
    ∀ ev, ev ∈ t → ∀ c, c ∈ ev.ceilings → c.allows ev.effect := by
  intro ev hev c hc
  rcases (run_sound hP h ht (EnvOk.nil (σ := fun _ => Effs.none)) ev hev).2 c hc with hnil | hall
  · cases hnil
  · exact hall

/-! ## Confirmation -/

/-- Every operation in a statement, closure bodies included, carries the
confirmation it needs: the checker's rule for each operation. -/
inductive Confirmed : Stmt → Prop
  | op {o} : o.confirmed = true → Confirmed (.op o)
  | seq {s₁ s₂} : Confirmed s₁ → Confirmed s₂ → Confirmed (.seq s₁ s₂)
  | choice {s₁ s₂} : Confirmed s₁ → Confirmed s₂ → Confirmed (.choice s₁ s₂)
  | letClosure {x k ps body rest} : Confirmed body → Confirmed rest →
      Confirmed (.letClosure x k ps body rest)
  | letAlias {x k y rest} : Confirmed rest → Confirmed (.letAlias x k y rest)
  | letOpaque {x k ps body rest} : Confirmed body → Confirmed rest →
      Confirmed (.letOpaque x k ps body rest)
  | callClosure {x args ts} : Confirmed (.callClosure x args ts)
  | callFun {f args inst} : Confirmed (.callFun f args inst)
  | loop {body} : Confirmed body → Confirmed (.loop body)
  | stop : Confirmed .stop
  | letVal {x ex rest} : Confirmed rest → Confirmed (.letVal x ex rest)
  | tryOk {x ty y rest} : Confirmed rest → Confirmed (.tryOk x ty y rest)
  | matchTag {y tag z s₁ s₂} : Confirmed s₁ → Confirmed s₂ → Confirmed (.matchTag y tag z s₁ s₂)
  | noMatch {y} : Confirmed (.noMatch y)

mutual
inductive ValConfirmed : Val → Prop
  | closure {own ps body env ks} : Confirmed body → EnvConfirmed env →
      ValConfirmed (.closure own ps body env ks)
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
  | ok hl => exact ValConfirmed.ok (hρ.find hl)
  | err hl => exact ValConfirmed.err (hρ.find hl)
  | variant _ hl => exact ValConfirmed.variant ((hρ.find hl).underCeiling _)
  | empty => exact ValConfirmed.variant ValConfirmed.base

theorem bindArgs_confirmed {ρ} (h : EnvConfirmed ρ) :
    ∀ {ps as ρf}, BindArgs ρ ps as ρf → EnvConfirmed ρf := by
  intro ps as ρf hb
  induction hb with
  | nil => exact EnvConfirmed.nil
  | cons hl _ ih => exact EnvConfirmed.cons ((h.find hl).underCeiling _) ih

def ProgramConfirmed (P : Program) : Prop := ∀ f d, P.fns f = some d → Confirmed d.body

theorem run_confirmed {P} (hP : ProgramConfirmed P) :
    ∀ {ρ cs s n t st}, Run P ρ cs s n t st → Confirmed s → EnvConfirmed ρ →
    ∀ ev, ev ∈ t → ev.confirmed = true := by
  intro ρ cs s n t st h
  induction h with
  | cut => intro _ _ ev hev; cases hev
  | stop => intro _ _ ev hev; cases hev
  | seqStop _ _ ih =>
    intro hc henv ev hev
    cases hc with
    | seq h₁ _ => exact ih h₁ henv ev hev
  | loopDone => intro _ _ ev hev; cases hev
  | loopStep _ _ ih₁ ih₂ =>
    intro hc henv ev hev
    rcases List.mem_append.mp hev with hev | hev
    · cases hc with
      | loop hb => exact ih₁ hb henv ev hev
    · exact ih₂ hc henv ev hev
  | loopStop _ _ ih =>
    intro hc henv ev hev
    cases hc with
    | loop hb => exact ih hb henv ev hev
  | opEffect _ =>
    intro hc _ ev hev
    rw [List.mem_singleton] at hev
    subst hev
    cases hc with
    | op h => exact h
  | opNothing => intro _ _ ev hev; cases hev
  | fail => intro _ _ ev hev; cases hev
  | seq _ _ ih₁ ih₂ =>
    intro hc henv ev hev
    cases hc with
    | seq h₁ h₂ =>
      rcases List.mem_append.mp hev with hev | hev
      · exact ih₁ h₁ henv ev hev
      · exact ih₂ h₂ henv ev hev
  | choiceLeft _ ih =>
    intro hc henv ev hev
    cases hc with
    | choice h₁ _ => exact ih h₁ henv ev hev
  | choiceRight _ ih =>
    intro hc henv ev hev
    cases hc with
    | choice _ h₂ => exact ih h₂ henv ev hev
  | letClosure _ ih =>
    intro hc henv ev hev
    cases hc with
    | letClosure hb hr =>
      exact ih hr (EnvConfirmed.cons (ValConfirmed.closure hb henv) henv) ev hev
  | letAlias hl _ ih =>
    intro hc henv ev hev
    cases hc with
    | letAlias hr => exact ih hr (EnvConfirmed.cons ((henv.find hl).underCeiling _) henv) ev hev
  | letOpaque _ ih =>
    intro hc henv ev hev
    cases hc with
    | letOpaque hb hr =>
      exact ih hr (EnvConfirmed.cons (ValConfirmed.closure hb henv) henv) ev hev
  | callClosure hl _ _ hbind _ ih =>
    intro _ henv ev hev
    have hv := henv.find hl
    cases hv with
    | closure hb he =>
      refine ih hb (EnvConfirmed.append (EnvConfirmed.append he ?_) (bindArgs_confirmed henv hbind)) ev hev
      rename Option Name => own
      cases own with
      | none => exact EnvConfirmed.nil
      | some x => exact EnvConfirmed.cons (henv.find hl) EnvConfirmed.nil
  | @callFun ρ cs f args inst d ρf n t st hf _ hbind _ ih =>
    intro _ henv ev hev
    exact ih (hP f d hf) (bindArgs_confirmed henv hbind) ev hev
  | letVal hv _ ih =>
    intro hc henv ev hev
    cases hc with
    | letVal hr => exact ih hr (EnvConfirmed.cons (evalV_confirmed henv hv) henv) ev hev
  | tryOk hl _ _ ih =>
    intro hc henv ev hev
    cases hc with
    | tryOk hr =>
      have hv := henv.find hl
      cases hv with
      | ok hw => exact ih hr (EnvConfirmed.cons (hw.underCeiling _) henv) ev hev
  | tryErr _ => intro _ _ ev hev; cases hev
  | matchThen hl htag _ ih =>
    intro hc henv ev hev
    cases hc with
    | matchTag h₁ _ => exact ih h₁ (EnvConfirmed.cons ((henv.find hl).payload htag) henv) ev hev
  | matchElse hl _ _ _ ih =>
    intro hc henv ev hev
    cases hc with
    | matchTag _ h₂ => exact ih h₂ (EnvConfirmed.cons (henv.find hl) henv) ev hev

/-- A whole program whose operations and function bodies all carry their
confirmations has at any point performed only confirmed operations. -/
theorem program_confirmed {P s n t st} (hP : ProgramConfirmed P) (h : Run P [] [] s n t st)
    (hc : Confirmed s) : ∀ ev, ev ∈ t → ev.confirmed = true :=
  run_confirmed hP h hc EnvConfirmed.nil

/-! ## Value shapes

A program is shaped when every call passes its closure or function values
of the types its parameters want, every `let` binds a value of the type its
name gets, `?` meets only a `Result`, and a `match` meets only an enum or a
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
  | fn {k k' ts} : TyFits (.fn k ts) (.fn k' ts)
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

/-- `Shaped P Δ s`: in `s`, every call passes values of the types its
callee wants, every `let` gives its name the type of its value, and every
`?` and `match` meets a value it can take. -/
inductive Shaped (P : Program) : Shapes → Stmt → Prop
  | op {Δ o} : Shaped P Δ (.op o)
  | stop {Δ} : Shaped P Δ .stop
  | seq {Δ s₁ s₂} : Shaped P Δ s₁ → Shaped P Δ s₂ → Shaped P Δ (.seq s₁ s₂)
  | choice {Δ s₁ s₂} : Shaped P Δ s₁ → Shaped P Δ s₂ → Shaped P Δ (.choice s₁ s₂)
  | loop {Δ s} : Shaped P Δ s → Shaped P Δ (.loop s)
  | letClosure {Δ x k} {ps : Params} {body rest} :
      Shaped P (ps ++ (selfShapes (some x) (.fn k ps.types) ++ Δ)) body →
      Shaped P ((x, .fn k ps.types) :: Δ) rest → Shaped P Δ (.letClosure x k ps body rest)
  | letOpaque {Δ x k} {ps : Params} {body rest} : Shaped P (ps ++ Δ) body →
      Shaped P ((x, .fn k ps.types) :: Δ) rest → Shaped P Δ (.letOpaque x k ps body rest)
  /-- Another name repeats the type, ceiling included. -/
  | letAlias {Δ x k y rest t} : lookup Δ y = some t → t.ceiling = k → Shaped P ((x, t) :: Δ) rest →
      Shaped P Δ (.letAlias x k y rest)
  | callClosure {Δ x args k ts} : lookup Δ x = some (.fn k ts) → ArgsShaped Δ ts args →
      Shaped P Δ (.callClosure x args ts)
  | callFun {Δ f args inst d} : P.fns f = some d →
      ArgsShaped Δ (d.params.types.map (Ty.subst (instFun inst))) args →
      Shaped P Δ (.callFun f args inst)
  | letVal {Δ x ex rest t} : ValueShaped P Δ ex t → Shaped P ((x, t) :: Δ) rest →
      Shaped P Δ (.letVal x ex rest)
  | tryOk {Δ x ty y rest t e rem} : lookup Δ y = some (.result t e rem) → TyFits t ty →
      Shaped P ((x, ty) :: Δ) rest → Shaped P Δ (.tryOk x ty y rest)
  | matchTag {Δ y tag z s₁ s₂ t pt} : lookup Δ y = some t → armType P t tag = some pt →
      Shaped P ((z, pt) :: Δ) s₁ → Shaped P ((y, t.without tag) :: Δ) s₂ →
      Shaped P Δ (.matchTag y tag z s₁ s₂)
  | noMatch {Δ y t} : lookup Δ y = some t → t.exhausted → Shaped P Δ (.noMatch y)

/-- Every function's body is shaped, with its parameters' types. -/
def ShapeOk (P : Program) : Prop :=
  ∀ f d, P.fns f = some d → Shaped P d.params d.body

mutual
/-- `Has P t v`: `v` is a value of type `t`, with no type parameter left in
`t`. A closure's body is shaped in the environment it captured, whatever
profiles that environment's type parameters stood for. -/
inductive Has (P : Program) : Ty → Val → Prop
  | closure {θ Δ own k k' ps body env ks} : EnvShaped P θ Δ env →
      Shaped P (ps ++ (selfShapes own (.fn k' (Params.types ps)) ++ Δ)) body →
      Has P (.fn k (ps.types.map (Ty.subst θ))) (.closure own ps body env ks)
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
an unknown function; a value made from a name with none, or for a variant
nobody declared; a value that does not conform to the type declared
for it; a `?` on something other than a `Result`; a `match` on something
other than an enum or a `Result`, or one no arm of which matches.
`Interpreter.lean` proves that nothing the core's rules allow is missing here
(`interp_means`) and that each of these can happen (`interp_stuck_iff`).
A failure the program is given to handle is not one of these: that is
`Eval.fail`, or the `Err` a later `letVal` binds. -/
inductive Stuck (P : Program) : Env → Stmt → Prop
  | callUnbound {ρ x args ts} : lookup ρ x = none → Stuck P ρ (.callClosure x args ts)
  | callNotClosure {ρ x args ts v} : lookup ρ x = some v →
      (∀ own ps body ρ' ks, v ≠ .closure own ps body ρ' ks) → Stuck P ρ (.callClosure x args ts)
  | callType {ρ x args ts own ps body ρ' ks} : lookup ρ x = some (.closure own ps body ρ' ks) →
      agrees ts ps.types = false → Stuck P ρ (.callClosure x args ts)
  | callArgType {ρ x args ts own ps body ρ' ks} : lookup ρ x = some (.closure own ps body ρ' ks) →
      ¬ ArgsConform ρ ts args → Stuck P ρ (.callClosure x args ts)
  | callBody {ρ x args ts own ps body ρ' ks ρa} : lookup ρ x = some (.closure own ps body ρ' ks) →
      agrees ts ps.types = true → BindArgs ρ ps args ρa →
      Stuck P (ρa ++ (selfEnv own (.closure own ps body ρ' ks) ++ ρ')) body → Stuck P ρ (.callClosure x args ts)
  | funUnknown {ρ f args inst} : P.fns f = none → Stuck P ρ (.callFun f args inst)
  | funArgType {ρ f args inst d} : P.fns f = some d → ¬ ArgsConform ρ d.params.types args →
      Stuck P ρ (.callFun f args inst)
  | funBody {ρ f args inst d ρf} : P.fns f = some d → BindArgs ρ d.params args ρf → Stuck P ρf d.body →
      Stuck P ρ (.callFun f args inst)
  | aliasUnbound {ρ x k y rest} : lookup ρ y = none → Stuck P ρ (.letAlias x k y rest)
  | aliasRest {ρ x k y rest v} : lookup ρ y = some v → Stuck P ((x, v.underCeiling k) :: ρ) rest →
      Stuck P ρ (.letAlias x k y rest)
  | closureRest {ρ x k ps body rest} : Stuck P ((x, .closure (some x) ps body ρ k.toList) :: ρ) rest →
      Stuck P ρ (.letClosure x k ps body rest)
  | opaqueRest {ρ x k ps body rest} : Stuck P ((x, .closure none ps body ρ k.toList) :: ρ) rest →
      Stuck P ρ (.letOpaque x k ps body rest)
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
  | seqRight {ρ cs s₁ s₂ t} : Eval P ρ cs s₁ t false → Stuck P ρ s₂ → Stuck P ρ (.seq s₁ s₂)
  | choiceLeft {ρ s₁ s₂} : Stuck P ρ s₁ → Stuck P ρ (.choice s₁ s₂)
  | choiceRight {ρ s₁ s₂} : Stuck P ρ s₂ → Stuck P ρ (.choice s₁ s₂)
  | loopBody {ρ body} : Stuck P ρ body → Stuck P ρ (.loop body)
  | loopAgain {ρ cs body t} : Eval P ρ cs body t false → Stuck P ρ (.loop body) →
      Stuck P ρ (.loop body)

/-! ### Lemmas about types -/

theorem Ty.subst_subst (ι θ : Name → PTy) : ∀ t : Ty,
    (t.subst ι).subst θ = t.subst (fun v => (ι v).subst θ)
  | .fn k ts => by
    simp only [Ty.subst, List.map_map]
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
  | .fn k ts, u, h => by
    cases u with
    | fn k' us =>
      simp only [Ty.subst, Ty.fn.injEq] at h
      simp only [Ty.agree, h.1, decide_true, Bool.true_and]
      exact agrees_of_subst ts us h.2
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

theorem Has.closure_inv {P k ts v} (h : Has P (.fn k ts) v) :
    ∃ own ps body env ks, v = .closure own ps body env ks ∧ ∃ θ Δ k', ts = ps.types.map (Ty.subst θ) ∧
      EnvShaped P θ Δ env ∧ Shaped P (ps ++ (selfShapes own (.fn k' ps.types) ++ Δ)) body := by
  cases h with
  | closure he hb => exact ⟨_, _, _, _, _, rfl, _, _, _, rfl, he, hb⟩

theorem Has.fits {P} : ∀ {t t'}, TyFits t t' → ∀ {v}, Has P t v → Has P t' v
  | _, _, .refl, _, h => h
  | _, _, .fn, _, h => by
    obtain ⟨_, _, _, _, _, rfl, _, _, _, rfl, he, hb⟩ := h.closure_inv
    exact Has.closure he hb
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
  | .fn k ts, v, h => by
    simp only [Ty.subst] at h
    obtain ⟨_, _, _, _, _, rfl, _, _, _, hts, _, _⟩ := h.closure_inv
    exact agrees_of_subst _ _ hts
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
    | closure he hb => exact Has.closure he hb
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
  | fn _ _ => simp [armType] at ha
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
  | fn _ _ => exact h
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
  | fn _ _ => exact hx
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
  | fn _ _ => simp [armType] at ha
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
      exact Has.ok (by decide) (Has.fits (TyFits.subst hf) (he.at hy hl))
  | err hl =>
    cases ht with
    | err hy hf =>
      simp only [Ty.res, Ty.subst]
      exact Has.err (by decide) (Has.fits (TyFits.subst hf) (he.at hy hl))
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

/-! ### The theorem -/

/-- A shaped statement, run where every name holds a value of its type,
reaches nothing it cannot do. -/
theorem shaped_not_stuck {P} (hP : ShapeOk P) :
    ∀ {ρ s}, Stuck P ρ s → ∀ {Δ θ}, Shaped P Δ s → EnvShaped P θ Δ ρ → False := by
  intro ρ s h
  induction h with
  | callUnbound hl =>
    intro Δ θ hs he
    cases hs with
    | callClosure hx _ =>
      obtain ⟨v, hv, _⟩ := he.find hx
      rw [hl] at hv
      cases hv
  | callNotClosure hl hnc =>
    intro Δ θ hs he
    cases hs with
    | callClosure hx _ =>
      have hv := he.at hx hl
      simp only [Ty.subst] at hv
      obtain ⟨_, _, _, _, _, rfl, _⟩ := hv.closure_inv
      exact hnc _ _ _ _ _ rfl
  | callType hl hne =>
    intro Δ θ hs he
    cases hs with
    | callClosure hx _ =>
      have hv := he.at hx hl
      simp only [Ty.subst] at hv
      obtain ⟨_, _, _, _, _, heq, _, _, _, hts, _⟩ := hv.closure_inv
      cases heq
      rw [agrees_of_subst _ _ hts] at hne
      cases hne
  | callArgType hl hnc =>
    intro Δ θ hs he
    cases hs with
    | callClosure hx hargs => exact hnc (argsConform_of_shaped he hargs (θ' := θ) rfl)
  | @callBody ρ x args ts own ps body ρ' ks ρa hl _ hbind _ ih =>
    intro Δ θ hs he
    cases hs with
    | callClosure hx hargs =>
      have hv := he.at hx hl
      simp only [Ty.subst] at hv
      obtain ⟨_, _, _, _, _, heq, θ', Δ', k', hts, hec, hbody⟩ := hv.closure_inv
      cases heq
      refine ih hbody (EnvShaped.append (EnvShaped.append hec ?_) (bindArgs_shaped he hbind hargs hts))
      cases own with
      | none => exact EnvShaped.nil
      | some x =>
        refine EnvShaped.cons ?_ EnvShaped.nil
        simp only [Ty.subst]
        exact Has.closure hec hbody
  | funUnknown hf =>
    intro Δ θ hs _
    cases hs with
    | callFun hf' _ =>
      rw [hf] at hf'
      cases hf'
  | funArgType hf hnc =>
    intro Δ θ hs he
    cases hs with
    | callFun hf' hargs =>
      rw [hf] at hf'
      cases hf'
      exact hnc (argsConform_of_shaped he hargs (by rw [List.map_map]; exact List.map_congr_left fun t _ => Ty.subst_subst _ θ t))
  | funBody hf hbind _ ih =>
    intro Δ θ hs he
    cases hs with
    | callFun hf' hargs =>
      rw [hf] at hf'
      cases hf'
      exact ih (hP _ _ hf) (bindArgs_shaped he hbind hargs
        (by rw [List.map_map]; exact List.map_congr_left fun t _ => Ty.subst_subst _ θ t))
  | aliasUnbound hl =>
    intro Δ θ hs he
    cases hs with
    | letAlias hy _ _ =>
      obtain ⟨v, hv, _⟩ := he.find hy
      rw [hl] at hv
      cases hv
  | aliasRest hl _ ih =>
    intro Δ θ hs he
    cases hs with
    | letAlias hy _ hr => exact ih hr (EnvShaped.cons ((he.at hy hl).underCeiling _) he)
  | closureRest _ ih =>
    intro Δ θ hs he
    cases hs with
    | letClosure hb hr =>
      refine ih hr (EnvShaped.cons ?_ he)
      simp only [Ty.subst]
      exact Has.closure he hb
  | opaqueRest _ ih =>
    intro Δ θ hs he
    cases hs with
    | letOpaque hb hr =>
      refine ih hr (EnvShaped.cons ?_ he)
      simp only [Ty.subst]
      exact Has.closure (own := none) (k' := none) he hb
  | valNone hno =>
    intro Δ θ hs he
    cases hs with
    | letVal ht _ =>
      obtain ⟨v, hv⟩ := valueShaped_evalV he ht
      exact hno v hv
  | valRest hv _ ih =>
    intro Δ θ hs he
    cases hs with
    | letVal ht hr => exact ih hr (EnvShaped.cons (evalV_has he hv ht) he)
  | tryUnbound hl =>
    intro Δ θ hs he
    cases hs with
    | tryOk hy _ _ =>
      obtain ⟨v, hv, _⟩ := he.find hy
      rw [hl] at hv
      cases hv
  | tryNotResult hl hok herr =>
    intro Δ θ hs he
    cases hs with
    | tryOk hy _ _ =>
      have hvs := he.at hy hl
      simp only [Ty.subst] at hvs
      rcases Has.result_inv hvs with ⟨w, rfl, _⟩ | ⟨w, rfl⟩
      · exact hok w rfl
      · exact herr w rfl
  | tryType hl hnc =>
    intro Δ θ hs he
    cases hs with
    | tryOk hy hf _ =>
      have hvs := he.at hy hl
      simp only [Ty.subst] at hvs
      rcases Has.result_inv hvs with ⟨w, hw, hws⟩ | ⟨w, hw⟩
      · cases hw
        exact hnc (Has.conforms (Has.fits (TyFits.subst hf) hws))
      · cases hw
  | tryRest hl _ ih =>
    intro Δ θ hs he
    cases hs with
    | tryOk hy hf hr =>
      have hvs := he.at hy hl
      simp only [Ty.subst] at hvs
      rcases Has.result_inv hvs with ⟨w, hw, hws⟩ | ⟨w, hw⟩
      · cases hw
        exact ih hr (EnvShaped.cons ((Has.fits (TyFits.subst hf) hws).underCeiling _) he)
      · cases hw
  | matchUnbound hl =>
    intro Δ θ hs he
    cases hs with
    | matchTag hy _ _ _ =>
      obtain ⟨v, hv, _⟩ := he.find hy
      rw [hl] at hv
      cases hv
  | matchNotTagged hl hnone =>
    intro Δ θ hs he
    cases hs with
    | matchTag hy ha _ _ => exact Has.tagged (he.at hy hl) ha hnone
  | matchThen hl htag _ ih =>
    intro Δ θ hs he
    cases hs with
    | matchTag hy ha h₁ _ => exact ih h₁ (EnvShaped.cons (Has.payload (he.at hy hl) htag ha) he)
  | matchElse hl htag hne _ ih =>
    intro Δ θ hs he
    cases hs with
    | matchTag hy _ _ h₂ => exact ih h₂ (EnvShaped.cons (Has.without (he.at hy hl) htag hne) he)
  | noMatch =>
    intro Δ θ hs he
    cases hs with
    | noMatch hy hx =>
      obtain ⟨v, _, hvs⟩ := he.find hy
      exact Has.not_exhausted hvs hx
  | seqLeft _ ih =>
    intro Δ θ hs he
    cases hs with
    | seq h₁ _ => exact ih h₁ he
  | seqRight _ _ ih =>
    intro Δ θ hs he
    cases hs with
    | seq _ h₂ => exact ih h₂ he
  | choiceLeft _ ih =>
    intro Δ θ hs he
    cases hs with
    | choice h₁ _ => exact ih h₁ he
  | choiceRight _ ih =>
    intro Δ θ hs he
    cases hs with
    | choice _ h₂ => exact ih h₂ he
  | loopBody _ ih =>
    intro Δ θ hs he
    cases hs with
    | loop hb => exact ih hb he
  | loopAgain _ _ ih =>
    intro Δ θ hs he
    exact ih hs he

/-- A whole shaped program, run from nothing, reaches nothing it cannot
do. -/
theorem program_shapes_sound {P s} (hP : ShapeOk P) (hs : Shaped P [] s) : ¬ Stuck P [] s :=
  fun h => shaped_not_stuck hP h hs (EnvShaped.nil (θ := fun v => .var v))

end NucleScript
