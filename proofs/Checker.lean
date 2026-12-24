import Interpreter

/-!
# A checker Lean can run

`check` computes, for a statement in a context, the effects `R` and the
parameters without a ceiling `U` that the rules in `NucleScriptCore` give
it, or `none` when the rules reject it. `check_sound` proves that whatever
it returns is a derivation of `Typed`, so its verdicts carry the theorems
proved there: `accept_effects_sound`, `accept_ceilings_sound` and
`accept_confirmed` restate them for a program `check`, `programOkB` and
`confirmedB` accept, whether or not its run ends. They ask for the list of
the program's functions to be complete (`hcover`); `programOf_covers` shows
that the program `nsl-check` builds from a list of functions has no others.

The differential test in `nucle_lang/tests/lean_differential.rs` runs this
checker (through `Main.lean`) on generated programs and compares its
verdicts with the Rust checker's.
-/

namespace NucleScript

/-! ## Effect sets that can be computed -/

/-- An effect set as three flags. -/
structure BEffs where
  syn : Bool
  seq : Bool
  des : Bool
  deriving DecidableEq, Repr, Inhabited

namespace BEffs

def none : BEffs := ⟨false, false, false⟩

def all : BEffs := ⟨true, true, true⟩

def union (a b : BEffs) : BEffs := ⟨a.syn || b.syn, a.seq || b.seq, a.des || b.des⟩

/-- Every effect in `a` is in `b`. -/
def sub (a b : BEffs) : Bool := (!a.syn || b.syn) && (!a.seq || b.seq) && (!a.des || b.des)

def toEffs (b : BEffs) : Effs
  | .synthesis => b.syn = true
  | .sequencing => b.seq = true
  | .destructive => b.des = true

def ofEff : Option Eff → BEffs
  | Option.none => BEffs.none
  | some .synthesis => ⟨true, false, false⟩
  | some .sequencing => ⟨false, true, false⟩
  | some .destructive => ⟨false, false, true⟩

theorem toEffs_none : BEffs.none.toEffs = Effs.none := by
  funext e
  cases e <;> simp [toEffs, BEffs.none, Effs.none]

theorem toEffs_all : BEffs.all.toEffs = Effs.all := by
  funext e
  cases e <;> simp [toEffs, BEffs.all, Effs.all]

theorem toEffs_union (a b : BEffs) : (a.union b).toEffs = Effs.union a.toEffs b.toEffs := by
  funext e
  cases e <;> simp [toEffs, union, Effs.union]

theorem toEffs_ofEff (o : Option Eff) : (ofEff o).toEffs = fun e => o = some e := by
  funext e
  cases o with
  | none => cases e <;> simp [toEffs, ofEff, BEffs.none]
  | some x => cases x <;> cases e <;> simp [toEffs, ofEff]

theorem sub_sound {a b : BEffs} (h : a.sub b = true) : Effs.Sub a.toEffs b.toEffs := by
  intro e he
  simp only [sub, Bool.and_eq_true, Bool.or_eq_true, Bool.not_eq_true'] at h
  obtain ⟨⟨h₁, h₂⟩, h₃⟩ := h
  cases e <;> simp only [toEffs] at he ⊢
  · rcases h₁ with h₁ | h₁
    · rw [h₁] at he; cases he
    · exact h₁
  · rcases h₂ with h₂ | h₂
    · rw [h₂] at he; cases he
    · exact h₂
  · rcases h₃ with h₃ | h₃
    · rw [h₃] at he; cases he
    · exact h₃

end BEffs

def Ceiling.ballows : Ceiling → BEffs
  | .hardware => ⟨true, true, false⟩
  | .synthesis => ⟨true, false, false⟩
  | .sequencing => ⟨false, true, false⟩
  | .physicalKey => ⟨false, false, true⟩

theorem Ceiling.ballows_toEffs (c : Ceiling) : c.ballows.toEffs = c.allows := by
  funext e
  cases c <;> cases e <;> simp [Ceiling.ballows, BEffs.toEffs, Ceiling.allows]

/-! ## Contexts that can be computed -/

inductive CBinding where
  | known (R : BEffs) (U : List Param) (own : List Param)
  | param (p : Param)
  | data (k : Kind)

def CBinding.R : CBinding → BEffs
  | .known R _ _ => R
  | _ => BEffs.none

def CBinding.U : CBinding → List Param
  | .known _ U _ => U
  | .param p => [p]
  | .data _ => []

def CBinding.own : CBinding → List Param
  | .known _ _ own => own
  | _ => []

def CBinding.outer (b : CBinding) : List Param := outerOf b.U b.own

def CBinding.mayCallArgs : CBinding → Bool
  | .known _ _ own => !own.isEmpty
  | .param _ => true
  | .data _ => false

def CBinding.addsAll : CBinding → Bool
  | .param _ => true
  | _ => false

def CBinding.isClosure : CBinding → Bool
  | .data _ => false
  | _ => true

def CBinding.toBinding : CBinding → Binding
  | .known R U own => .known R.toEffs U own
  | .param p => .param p
  | .data k => .data k

theorem CBinding.toBinding_R (b : CBinding) : b.toBinding.R = b.R.toEffs := by
  cases b <;> first | rfl | exact BEffs.toEffs_none.symm

theorem CBinding.toBinding_U (b : CBinding) : b.toBinding.U = b.U := by
  cases b <;> rfl

theorem CBinding.toBinding_outer (b : CBinding) : b.toBinding.outer = b.outer := by
  cases b <;> rfl

theorem CBinding.toBinding_mayCallArgs (b : CBinding) : b.toBinding.mayCallArgs = b.mayCallArgs := by
  cases b <;> rfl

theorem CBinding.toBinding_addsAll (b : CBinding) : b.toBinding.addsAll = b.addsAll := by
  cases b <;> rfl

theorem CBinding.toBinding_isClosure (b : CBinding) : b.toBinding.isClosure = b.isClosure := by
  cases b <;> rfl

abbrev CCtx := List (Name × CBinding)

def CCtx.toCtx : CCtx → Ctx
  | [] => []
  | (x, b) :: Γ => (x, b.toBinding) :: CCtx.toCtx Γ

theorem CCtx.toCtx_append : ∀ (Γ₁ Γ₂ : CCtx), CCtx.toCtx (Γ₁ ++ Γ₂) = CCtx.toCtx Γ₁ ++ CCtx.toCtx Γ₂
  | [], _ => rfl
  | (x, b) :: Γ₁, Γ₂ => by simp [CCtx.toCtx, CCtx.toCtx_append Γ₁ Γ₂]

theorem CCtx.mem_toCtx {y : Name} {b : Binding} : ∀ {Γ : CCtx}, (y, b) ∈ CCtx.toCtx Γ →
    ∃ c, (y, c) ∈ Γ ∧ b = c.toBinding
  | [], h => by simp [CCtx.toCtx] at h
  | (x, c) :: Γ, h => by
    simp only [CCtx.toCtx, List.mem_cons, Prod.mk.injEq] at h
    rcases h with ⟨rfl, rfl⟩ | h
    · exact ⟨c, by simp, rfl⟩
    · obtain ⟨c', hc', rfl⟩ := CCtx.mem_toCtx h
      exact ⟨c', List.mem_cons_of_mem _ hc', rfl⟩

theorem CCtx.lookup_toCtx {x : Name} {b : CBinding} :
    ∀ {Γ : CCtx}, lookup Γ x = some b → lookup (CCtx.toCtx Γ) x = some b.toBinding := by
  intro Γ h
  induction Γ with
  | nil => simp [lookup] at h
  | cons yb Γ ih =>
    obtain ⟨y, c⟩ := yb
    by_cases hyx : y = x
    · simp [lookup, hyx] at h
      subst h
      simp [CCtx.toCtx, lookup, hyx]
    · simp [lookup, hyx] at h
      simp [CCtx.toCtx, lookup, hyx, ih h]

def cofKind : Kind → CBinding
  | .closure none => .known BEffs.all [("*", 0)] [("*", 0)]
  | .closure (some c) => .known c.ballows [] []
  | k => .data k

theorem cofKind_toBinding (k : Kind) : (cofKind k).toBinding = ofKind k := by
  cases k with
  | closure c =>
    cases c with
    | none => simp only [cofKind, ofKind, CBinding.toBinding, untraced, BEffs.toEffs_all]
    | some c => simp only [cofKind, ofKind, CBinding.toBinding, Ceiling.ballows_toEffs]
  | _ => rfl

def cparamBinding (i : Nat) (p : Name) (t : Ty) : CBinding :=
  match t.kind with
  | .closure none => .param (p, i)
  | k => cofKind k

theorem cparamBinding_toBinding (i : Nat) (p : Name) (t : Ty) :
    (cparamBinding i p t).toBinding = paramBinding i p t := by
  unfold cparamBinding paramBinding
  cases t.kind with
  | closure c =>
    cases c with
    | none => rfl
    | some c => exact cofKind_toBinding _
  | _ => rfl

def cparamCtx (i : Nat) : Params → CCtx
  | [] => []
  | (p, t) :: ps => (p, cparamBinding i p t) :: cparamCtx i ps

theorem cparamCtx_toCtx (i : Nat) : ∀ ps, CCtx.toCtx (cparamCtx i ps) = paramCtx i ps
  | [] => rfl
  | (p, t) :: ps => by
    simp only [cparamCtx, paramCtx, CCtx.toCtx, cparamBinding_toBinding, cparamCtx_toCtx i ps]

/-- `Binding.payload`, computed. -/
def CBinding.payload (P : Program) (b : CBinding) (tag : Name) : CBinding :=
  match b with
  | .data (.result t e) => if tag = "Ok" then cofKind t else cofKind e
  | .data (.enum e) => match P.payload e tag with
    | some t => cofKind t.kind
    | none => cofKind (.closure none)
  | _ => cofKind (.closure none)

theorem CBinding.payload_toBinding (P : Program) (b : CBinding) (tag : Name) :
    (b.payload P tag).toBinding = b.toBinding.payload P tag := by
  have hu : (cofKind (.closure none)).toBinding = untraced := cofKind_toBinding _
  cases b with
  | known => exact hu
  | param => exact hu
  | data k =>
    cases k with
    | plain => exact hu
    | closure => exact hu
    | result t e =>
      show (if tag = "Ok" then cofKind t else cofKind e).toBinding = if tag = "Ok" then ofKind t else ofKind e
      split <;> exact cofKind_toBinding _
    | enum e =>
      simp only [CBinding.payload, Binding.payload, CBinding.toBinding]
      cases P.payload e tag with
      | some t => exact cofKind_toBinding _
      | none => exact hu

/-- A number no parameter a binding in scope uses has. -/
def CCtx.next (Γ : CCtx) : Nat :=
  Γ.foldr (fun xb n => xb.2.U.foldr (fun q n => max (q.2 + 1) n) n) 0

theorem CCtx.lt_next {y : Name} {b : CBinding} {q : Param} (hq : q ∈ b.U) :
    ∀ {Γ : CCtx}, (y, b) ∈ Γ → q.2 < Γ.next := by
  have grows : ∀ (U : List Param) (n : Nat), n ≤ U.foldr (fun q n => max (q.2 + 1) n) n := by
    intro U n
    induction U with
    | nil => exact Nat.le_refl n
    | cons q U ih => exact Nat.le_trans ih (Nat.le_max_right _ _)
  have covers : ∀ (U : List Param) (n : Nat), q ∈ U → q.2 < U.foldr (fun q n => max (q.2 + 1) n) n := by
    intro U n h
    induction U with
    | nil => cases h
    | cons p U ih =>
      rcases List.mem_cons.mp h with rfl | h
      · exact Nat.lt_of_lt_of_le (Nat.lt_succ_self _) (Nat.le_max_left _ _)
      · exact Nat.lt_of_lt_of_le (ih h) (Nat.le_max_right _ _)
  intro Γ h
  induction Γ with
  | nil => cases h
  | cons xb Γ ih =>
    rcases List.mem_cons.mp h with rfl | h
    · exact covers _ _ hq
    · exact Nat.lt_of_lt_of_le (ih h) (grows _ _)

theorem CCtx.fresh_next (Γ : CCtx) (ps : Params) : Fresh (owns Γ.next ps) Γ.toCtx := by
  intro y b hb q hq hown
  obtain ⟨c, hc, rfl⟩ := CCtx.mem_toCtx hb
  rw [CBinding.toBinding_outer] at hq
  have hlt := CCtx.lt_next (mem_outerOf.mp hq).1 hc
  obtain ⟨p, _, rfl⟩ := List.mem_map.mp hown
  exact Nat.lt_irrefl _ hlt

/-! ## The checker -/

mutual
/-- Whether two types are the same. -/
def Ty.same : Ty → Ty → Bool
  | .fn k ts r, .fn k' us r' => decide (k = k') && allSame ts us && r.same r'
  | .pool p, .pool q => decide (p = q)
  | .base b, .base c => decide (b = c)
  | .result t e r, .result t' e' r' => t.same t' && e.same e' && decide (r = r')
  | .enum e r, .enum e' r' => decide (e = e') && decide (r = r')
  | _, _ => false

def allSame : List Ty → List Ty → Bool
  | [], [] => true
  | t :: ts, u :: us => t.same u && allSame ts us
  | _, _ => false
end

mutual
theorem Ty.same_sound : ∀ {t u : Ty}, t.same u = true → t = u
  | .fn k ts r, u, h => by
    cases u with
    | fn k' us r' =>
      simp only [Ty.same, Bool.and_eq_true, decide_eq_true_eq] at h
      rw [h.1.1, allSame_sound h.1.2, Ty.same_sound h.2]
    | _ => simp [Ty.same] at h
  | .pool p, u, h => by
    cases u with
    | pool q => simp only [Ty.same, decide_eq_true_eq] at h; rw [h]
    | _ => simp [Ty.same] at h
  | .base b, u, h => by
    cases u with
    | base c => simp only [Ty.same, decide_eq_true_eq] at h; rw [h]
    | _ => simp [Ty.same] at h
  | .result t e r, u, h => by
    cases u with
    | result t' e' r' =>
      simp only [Ty.same, Bool.and_eq_true, decide_eq_true_eq] at h
      rw [Ty.same_sound h.1.1, Ty.same_sound h.1.2, h.2]
    | _ => simp [Ty.same] at h
  | .enum e r, u, h => by
    cases u with
    | enum e' r' =>
      simp only [Ty.same, Bool.and_eq_true, decide_eq_true_eq] at h
      rw [h.1, h.2]
    | _ => simp [Ty.same] at h

theorem allSame_sound : ∀ {ts us : List Ty}, allSame ts us = true → ts = us
  | [], [], _ => rfl
  | [], _ :: _, h => by simp [allSame] at h
  | _ :: _, [], h => by simp [allSame] at h
  | t :: ts, u :: us, h => by
    simp only [allSame, Bool.and_eq_true] at h
    rw [Ty.same_sound h.1, allSame_sound h.2]
end

def fitsB (k : Option Ceiling) (R : BEffs) (U : List Param) : Bool :=
  match k with
  | none => true
  | some c => U.isEmpty && R.sub c.ballows

theorem fitsB_sound {k : Option Ceiling} {R : BEffs} {U : List Param} (h : fitsB k R U = true) :
    Fits k R.toEffs U := by
  intro c hk
  subst hk
  simp only [fitsB, Bool.and_eq_true, List.isEmpty_iff] at h
  obtain ⟨hU, hR⟩ := h
  refine ⟨hU, ?_⟩
  have := BEffs.sub_sound hR
  rw [Ceiling.ballows_toEffs] at this
  exact this

/-- `ArgsOk`, computed: what a call passes against the types it is passed
as. -/
def argsCheck (Γ : CCtx) (add : Bool) : List Ty → List Name → Option (BEffs × List Param)
  | [], [] => some (BEffs.none, [])
  | t :: ts, a :: as =>
    match lookup Γ a, argsCheck Γ add ts as with
    | some b, some (R, U) =>
      match t.kind with
      | .closure none => if b.isClosure then some (b.R.union R, b.outer ++ U) else none
      | .closure (some c) =>
        if b.isClosure && (b.U.isEmpty && b.R.sub c.ballows) then some (if add then b.R.union R else R, U) else none
      | k => match b with
        | .data k' => if k' = k then some (R, U) else none
        | _ => none
    | _, _ => none
  | _, _ => none

/-- `ReturnOk`, computed. -/
def returnCheck (Γ : CCtx) (T : Ty) (a : Name) : Bool :=
  (argsCheck Γ false [T] [a]).isSome || match T with
    | .result t _ _ => !t.kind.isResult && (argsCheck Γ false [t] [a]).isSome
    | _ => false

/-- `ValueOk`, computed. -/
def valueCheck (P : Program) (Γ : CCtx) : VExpr → Bool
  | .pool _ => true
  | .outcome _ => true
  | .lit _ => true
  | .ok t _ a => (argsCheck Γ false [t] [a]).isSome
  | .err _ e a => (argsCheck Γ false [e] [a]).isSome
  | .variant e tag (some a) =>
    match P.payload e tag with
    | some t => (argsCheck Γ false [t] [a]).isSome
    | none => false
  | .variant e tag none =>
    match P.payload e tag with
    | some t => decide (t.kind = .plain)
    | none => false

/-- What a closure that calls itself does: `step R U` is what its body does if
a call to itself does `R` and `U`, which grow from nothing until the body does
no more than that. -/
def settle (step : BEffs → List Param → Option (BEffs × List Param)) :
    Nat → BEffs → List Param → Option (BEffs × List Param)
  | 0, _, _ => none
  | n + 1, R, U =>
    match step R U with
    | some (Rb, Ub) =>
      if Rb.sub R && Ub.all fun q => decide (q ∈ U) then some (R, U)
      else settle step n (R.union Rb) (U ++ Ub.filter fun q => decide (q ∉ U))
    | none => none

theorem settle_sound {step : BEffs → List Param → Option (BEffs × List Param)} {R' : BEffs} {U' : List Param} :
    ∀ {n R U}, settle step n R U = some (R', U') →
    ∃ Rb Ub, step R' U' = some (Rb, Ub) ∧ Rb.sub R' = true ∧ ∀ q, q ∈ Ub → q ∈ U' := by
  intro n
  induction n with
  | zero => intro R U h; cases h
  | succ n ih =>
    intro R U h
    simp only [settle] at h
    split at h
    · rename_i Rb Ub hs
      split at h
      · rename_i hfix
        cases h
        simp only [Bool.and_eq_true, List.all_eq_true, decide_eq_true_eq] at hfix
        exact ⟨Rb, Ub, hs, hfix.1, hfix.2⟩
      · exact ih h
    · cases h

def check (P : Program) (Φ : Name → BEffs) : Ty → CCtx → Stmt → Option (BEffs × List Param)
  | _, _, .op o => some (BEffs.ofEff o.effect, [])
  | T, Γ, .ret T' a => if T'.same T && returnCheck Γ T a then some (BEffs.none, []) else none
  | T, Γ, .loop body => check P Φ T Γ body
  | T, Γ, .seq s₁ s₂ =>
    match check P Φ T Γ s₁, check P Φ T Γ s₂ with
    | some (R₁, U₁), some (R₂, U₂) => some (R₁.union R₂, U₁ ++ U₂)
    | _, _ => none
  | T, Γ, .choice s₁ s₂ =>
    match check P Φ T Γ s₁, check P Φ T Γ s₂ with
    | some (R₁, U₁), some (R₂, U₂) => some (R₁.union R₂, U₁ ++ U₂)
    | _, _ => none
  | T, Γ, .letClosure x k ps r body rest =>
    -- Each round that changes something adds one of three effects or one of
    -- the parameters in sight.
    match settle (fun R U => check P Φ r (cparamCtx Γ.next ps ++ (x, .known R U (owns Γ.next ps)) :: Γ) body)
        (Γ.length + ps.length + 5) BEffs.none [] with
    | some (R, U) => if fitsB k R U then check P Φ T ((x, .known R U (owns Γ.next ps)) :: Γ) rest else none
    | none => none
  | T, Γ, .letAlias x k y rest =>
    match lookup Γ y with
    | some b => if fitsB k b.R b.U then check P Φ T ((x, b) :: Γ) rest else none
    | none => none
  | T, Γ, .callClosure x g args ts r rest =>
    match lookup Γ g with
    | some b =>
      match argsCheck Γ b.addsAll ts args, check P Φ T ((x, cofKind r.kind) :: Γ) rest with
      | some (R, U), some (R₂, U₂) =>
        if b.mayCallArgs then some ((b.R.union R).union R₂, (b.outer ++ U) ++ U₂)
        else some ((b.R.union BEffs.none).union R₂, (b.outer ++ []) ++ U₂)
      | _, _ => none
    | none => none
  | T, Γ, .callFun x f args _ rest =>
    match P.fns f with
    | some d =>
      match argsCheck Γ false d.params.types args, check P Φ T ((x, cofKind d.ret.kind) :: Γ) rest with
      | some (R, U), some (R₂, U₂) => some (((Φ f).union R).union R₂, U ++ U₂)
      | _, _ => none
    | none => none
  | T, Γ, .letVal x ex rest => if valueCheck P Γ ex then check P Φ T ((x, .data ex.kind) :: Γ) rest else none
  | T, Γ, .tryOk x ty y rest =>
    match lookup Γ y with
    | some b =>
      if fitsB ty.ceiling (b.payload P "Ok").R (b.payload P "Ok").U then
        check P Φ T ((x, b.payload P "Ok") :: Γ) rest
      else none
    | none => none
  | T, Γ, .matchTag y tag z s₁ s₂ =>
    match lookup Γ y with
    | some b =>
      match check P Φ T ((z, b.payload P tag) :: Γ) s₁, check P Φ T ((y, b) :: Γ) s₂ with
      | some (R₁, U₁), some (R₂, U₂) => some (R₁.union R₂, U₁ ++ U₂)
      | _, _ => none
    | none => none
  | _, _, .noMatch _ => some (BEffs.none, [])

/-! ## The checker agrees with the rules -/

theorem toEffs_addIf (add : Bool) (A R : BEffs) :
    (if add then A.union R else R).toEffs = addIf add A.toEffs R.toEffs := by
  cases add <;> simp [addIf, BEffs.toEffs_union]

theorem argsCheck_sound {Γ : CCtx} {add : Bool} :
    ∀ {ts as R U}, argsCheck Γ add ts as = some (R, U) → ArgsOk (CCtx.toCtx Γ) add ts as R.toEffs U
  | [], [], R, U, h => by
    simp [argsCheck] at h
    obtain ⟨rfl, rfl⟩ := h
    rw [BEffs.toEffs_none]
    exact ArgsOk.nil
  | t :: ts, a :: as, R, U, h => by
    have data : ∀ {b : CBinding} {R' : BEffs} {U'}, lookup Γ a = some b → argsCheck Γ add ts as = some (R', U') →
        t.kind.isClosure = false →
        (match b with
          | .data k' => if k' = t.kind then some (R', U') else none
          | _ => none) = some (R, U) → ArgsOk (CCtx.toCtx Γ) add (t :: ts) (a :: as) R.toEffs U := by
      intro b R' U' hb hrest hk h
      cases b with
      | data k' =>
        simp only at h
        split at h
        · rename_i heq
          cases h
          subst heq
          exact ArgsOk.data hk (CCtx.lookup_toCtx hb) (argsCheck_sound hrest)
        · cases h
      | known => cases h
      | param => cases h
    simp only [argsCheck] at h
    split at h
    · rename_i b R' U' hb hrest
      split at h
      · rename_i hk
        split at h
        · rename_i hc
          simp only [Option.some.injEq, Prod.mk.injEq] at h
          obtain ⟨rfl, rfl⟩ := h
          rw [BEffs.toEffs_union, ← CBinding.toBinding_R, ← CBinding.toBinding_outer]
          exact ArgsOk.free hk (CCtx.lookup_toCtx hb) (by rw [CBinding.toBinding_isClosure]; exact hc)
            (argsCheck_sound hrest)
        · cases h
      · rename_i c hk
        split at h
        · rename_i hfit
          simp only [Option.some.injEq, Prod.mk.injEq] at h
          obtain ⟨rfl, rfl⟩ := h
          simp only [Bool.and_eq_true, List.isEmpty_iff] at hfit
          obtain ⟨hc, hU, hR⟩ := hfit
          have hsub := BEffs.sub_sound hR
          rw [Ceiling.ballows_toEffs, ← CBinding.toBinding_R] at hsub
          rw [toEffs_addIf, ← CBinding.toBinding_R]
          exact ArgsOk.held hk (CCtx.lookup_toCtx hb) (by rw [CBinding.toBinding_isClosure]; exact hc)
            (by rw [CBinding.toBinding_U]; exact hU) hsub (argsCheck_sound hrest)
        · cases h
      · rename_i hfree hheld
        refine data hb hrest ?_ h
        cases hk : t.kind with
        | closure c =>
          cases c with
          | none => exact absurd hk hfree
          | some c => exact absurd hk (hheld c)
        | _ => rfl
    · cases h
  | [], _ :: _, _, _, h => by simp [argsCheck] at h
  | _ :: _, [], _, _, h => by simp [argsCheck] at h

theorem valueCheck_sound {P : Program} {Γ : CCtx} : ∀ {ex}, valueCheck P Γ ex = true → ValueOk P (CCtx.toCtx Γ) ex := by
  have arg : ∀ {t a}, (argsCheck Γ false [t] [a]).isSome = true → ∃ R U, ArgsOk (CCtx.toCtx Γ) false [t] [a] R U := by
    intro t a h
    obtain ⟨⟨R, U⟩, h⟩ := Option.isSome_iff_exists.mp h
    exact ⟨_, _, argsCheck_sound h⟩
  intro ex h
  cases ex with
  | pool => exact .pool
  | outcome => exact .outcome
  | lit => exact .lit
  | ok t e a => obtain ⟨_, _, h⟩ := arg h; exact .ok h
  | err t e a => obtain ⟨_, _, h⟩ := arg h; exact .err h
  | variant e tag a =>
    cases a with
    | some a =>
      simp only [valueCheck] at h
      split at h
      · rename_i hp
        obtain ⟨_, _, h⟩ := arg h
        exact .variant hp h
      · cases h
    | none =>
      simp only [valueCheck] at h
      split at h
      · rename_i hp
        exact .empty hp (of_decide_eq_true h)
      · cases h

theorem returnCheck_sound {Γ : CCtx} {T : Ty} {a : Name} (h : returnCheck Γ T a = true) :
    ReturnOk (CCtx.toCtx Γ) T a := by
  have arg : ∀ {t}, (argsCheck Γ false [t] [a]).isSome = true → ∃ R U, ArgsOk (CCtx.toCtx Γ) false [t] [a] R U := by
    intro t h
    obtain ⟨⟨R, U⟩, h⟩ := Option.isSome_iff_exists.mp h
    exact ⟨_, _, argsCheck_sound h⟩
  rcases Bool.or_eq_true_iff.mp h with h | h
  · obtain ⟨_, _, h⟩ := arg h
    exact .same h
  · split at h
    · simp only [Bool.and_eq_true, Bool.not_eq_true'] at h
      obtain ⟨_, _, ha⟩ := arg h.2
      exact .wrapped h.1 ha
    · cases h

theorem check_sound {P : Program} {Φ : Name → BEffs} :
    ∀ {s T Γ R U}, check P Φ T Γ s = some (R, U) →
    Typed P (fun f => (Φ f).toEffs) T (CCtx.toCtx Γ) s R.toEffs U := by
  intro s
  induction s with
  | ret T' a =>
    intro T Γ R U h
    simp only [check] at h
    split at h
    · rename_i hr
      simp only [Bool.and_eq_true] at hr
      cases h
      rw [Ty.same_sound hr.1, BEffs.toEffs_none]
      exact Typed.ret (returnCheck_sound hr.2)
    · cases h
  | loop body ih =>
    intro T Γ R U h
    simp only [check] at h
    exact Typed.loop (ih h)
  | op o =>
    intro T Γ R U h
    simp [check] at h
    obtain ⟨rfl, rfl⟩ := h
    have heq : (BEffs.ofEff o.effect).toEffs = o.effs := BEffs.toEffs_ofEff o.effect
    rw [heq]
    exact Typed.op
  | seq s₁ s₂ ih₁ ih₂ =>
    intro T Γ R U h
    simp only [check] at h
    split at h
    · rename_i R₁ U₁ R₂ U₂ h₁ h₂
      simp at h
      obtain ⟨rfl, rfl⟩ := h
      rw [BEffs.toEffs_union]
      exact Typed.seq (ih₁ h₁) (ih₂ h₂)
    · cases h
  | choice s₁ s₂ ih₁ ih₂ =>
    intro T Γ R U h
    simp only [check] at h
    split at h
    · rename_i R₁ U₁ R₂ U₂ h₁ h₂
      simp at h
      obtain ⟨rfl, rfl⟩ := h
      rw [BEffs.toEffs_union]
      exact Typed.choice (ih₁ h₁) (ih₂ h₂)
    · cases h
  | letClosure x k ps r body rest ihb ihr =>
    intro T Γ R U h
    simp only [check] at h
    split at h
    · rename_i Rs Us hs
      split at h
      · rename_i hfit
        obtain ⟨Rb, Ub, hb, hR, hU⟩ := settle_sound hs
        have htb := ihb hb
        rw [CCtx.toCtx_append, cparamCtx_toCtx] at htb
        exact Typed.letClosure (CCtx.fresh_next Γ ps) htb (BEffs.sub_sound hR) hU (fitsB_sound hfit)
          (ihr (Γ := (x, .known Rs Us (owns Γ.next ps)) :: Γ) h)
      · cases h
    · cases h
  | letAlias x k y rest ih =>
    intro T Γ R U h
    simp only [check] at h
    split at h
    · rename_i b hb
      split at h
      · rename_i hfit
        refine Typed.letAlias (CCtx.lookup_toCtx hb) ?_ (ih (Γ := (x, b) :: Γ) h)
        rw [CBinding.toBinding_R, CBinding.toBinding_U]
        exact fitsB_sound hfit
      · cases h
    · cases h
  | callClosure x g args ts r rest ih =>
    intro T Γ R U h
    simp only [check] at h
    split at h
    · rename_i b hb
      split at h
      · rename_i R' U' R₂ U₂ hargs hrest
        have hargs' := argsCheck_sound hargs
        rw [← CBinding.toBinding_addsAll] at hargs'
        have hr := ih (Γ := (x, cofKind r.kind) :: Γ) hrest
        simp only [CCtx.toCtx, cofKind_toBinding] at hr
        have ht := Typed.callClosure (P := P) (Φ := fun f => (Φ f).toEffs) (CCtx.lookup_toCtx hb) hargs' hr
        simp only [argEffs, argUses, CBinding.toBinding_mayCallArgs, CBinding.toBinding_R,
          CBinding.toBinding_outer] at ht
        cases hm : b.mayCallArgs with
        | true =>
          simp only [hm, ite_true] at h ht
          simp only [Option.some.injEq, Prod.mk.injEq] at h
          obtain ⟨rfl, rfl⟩ := h
          rw [BEffs.toEffs_union, BEffs.toEffs_union]
          exact ht
        | false =>
          simp only [hm, Bool.false_eq_true, ite_false, Option.some.injEq, Prod.mk.injEq] at h ht
          obtain ⟨rfl, rfl⟩ := h
          rw [BEffs.toEffs_union, BEffs.toEffs_union, BEffs.toEffs_none]
          exact ht
      · cases h
    · cases h
  | callFun x f args inst rest ih =>
    intro T Γ R U h
    simp only [check] at h
    split at h
    · rename_i d hd
      split at h
      · rename_i R' U' R₂ U₂ hargs hrest
        have hr := ih (Γ := (x, cofKind d.ret.kind) :: Γ) hrest
        simp only [CCtx.toCtx, cofKind_toBinding] at hr
        simp only [Option.some.injEq, Prod.mk.injEq] at h
        obtain ⟨rfl, rfl⟩ := h
        rw [BEffs.toEffs_union, BEffs.toEffs_union]
        exact Typed.callFun hd (argsCheck_sound hargs) hr
      · cases h
    · cases h
  | letVal x ex rest ih =>
    intro T Γ R U h
    simp only [check] at h
    split at h
    · rename_i hex
      exact Typed.letVal (valueCheck_sound hex) (ih (Γ := (x, .data ex.kind) :: Γ) h)
    · cases h
  | tryOk x ty y rest ih =>
    intro T Γ R U h
    simp only [check] at h
    split at h
    · rename_i b hb
      split at h
      · rename_i hfit
        have hr := ih (Γ := (x, b.payload P "Ok") :: Γ) h
        have hfit := fitsB_sound hfit
        rw [← CBinding.toBinding_R, ← CBinding.toBinding_U, CBinding.payload_toBinding] at hfit
        simp only [CCtx.toCtx, CBinding.payload_toBinding] at hr
        exact Typed.tryOk (CCtx.lookup_toCtx hb) hfit hr
      · cases h
    · cases h
  | matchTag y tag z s₁ s₂ ih₁ ih₂ =>
    intro T Γ R U h
    simp only [check] at h
    split at h
    · rename_i b hb
      split at h
      · rename_i R₁ U₁ R₂ U₂ h₁ h₂
        simp at h
        obtain ⟨rfl, rfl⟩ := h
        have hr₁ := ih₁ (Γ := (z, b.payload P tag) :: Γ) h₁
        have hr₂ := ih₂ (Γ := (y, b) :: Γ) h₂
        simp only [CCtx.toCtx, CBinding.payload_toBinding] at hr₁
        simp only [CCtx.toCtx] at hr₂
        rw [BEffs.toEffs_union]
        exact Typed.matchTag (CCtx.lookup_toCtx hb) hr₁ hr₂
      · cases h
    · cases h
  | noMatch y =>
    intro T Γ R U h
    simp [check] at h
    obtain ⟨rfl, rfl⟩ := h
    rw [BEffs.toEffs_none]
    exact Typed.noMatch

/-! ## Whole programs -/

/-- Every function in `fs` checks, with its body's effects within `Φ`. -/
def programOkB (P : Program) (Φ : Name → BEffs) (fs : List Name) : Bool :=
  fs.all fun f =>
    match P.fns f with
    | some d =>
      match check P Φ d.ret (cparamCtx 0 d.params) d.body with
      | some (R, _) => R.sub (Φ f)
      | none => false
    | none => true

theorem programOkB_sound {P : Program} {Φ : Name → BEffs} {fs : List Name}
    (hcover : ∀ f d, P.fns f = some d → f ∈ fs) (h : programOkB P Φ fs = true) :
    ProgramOk P (fun f => (Φ f).toEffs) := by
  intro f d hd
  have hf := List.all_eq_true.mp h f (hcover f d hd)
  simp only [hd] at hf
  split at hf
  · rename_i R U hc
    refine ⟨R.toEffs, U, ?_, BEffs.sub_sound hf⟩
    have ht := check_sound hc
    rw [cparamCtx_toCtx] at ht
    exact ht
  · cases hf

/-- The confirmation rule, as a function. -/
def confirmedB : Stmt → Bool
  | .op o => o.confirmed
  | .seq s₁ s₂ => confirmedB s₁ && confirmedB s₂
  | .choice s₁ s₂ => confirmedB s₁ && confirmedB s₂
  | .letClosure _ _ _ _ body rest => confirmedB body && confirmedB rest
  | .letAlias _ _ _ rest => confirmedB rest
  | .callClosure _ _ _ _ _ rest => confirmedB rest
  | .callFun _ _ _ _ rest => confirmedB rest
  | .ret _ _ => true
  | .loop body => confirmedB body
  | .letVal _ _ rest => confirmedB rest
  | .tryOk _ _ _ rest => confirmedB rest
  | .matchTag _ _ _ s₁ s₂ => confirmedB s₁ && confirmedB s₂
  | .noMatch _ => true

theorem confirmedB_sound : ∀ {s}, confirmedB s = true → Confirmed s
  | .op o, h => Confirmed.op h
  | .seq s₁ s₂, h => by
    simp only [confirmedB, Bool.and_eq_true] at h
    exact Confirmed.seq (confirmedB_sound h.1) (confirmedB_sound h.2)
  | .choice s₁ s₂, h => by
    simp only [confirmedB, Bool.and_eq_true] at h
    exact Confirmed.choice (confirmedB_sound h.1) (confirmedB_sound h.2)
  | .letClosure _ _ _ _ body rest, h => by
    simp only [confirmedB, Bool.and_eq_true] at h
    exact Confirmed.letClosure (confirmedB_sound h.1) (confirmedB_sound h.2)
  | .letAlias _ _ _ rest, h => Confirmed.letAlias (confirmedB_sound h)
  | .callClosure _ _ _ _ _ _, h => Confirmed.callClosure (confirmedB_sound h)
  | .callFun _ _ _ _ _, h => Confirmed.callFun (confirmedB_sound h)
  | .ret _ _, _ => Confirmed.ret
  | .loop _, h => Confirmed.loop (confirmedB_sound h)
  | .letVal _ _ _, h => Confirmed.letVal (confirmedB_sound h)
  | .tryOk _ _ _ _, h => Confirmed.tryOk (confirmedB_sound h)
  | .matchTag _ _ _ _ _, h => by
    simp only [confirmedB, Bool.and_eq_true] at h
    exact Confirmed.matchTag (confirmedB_sound h.1) (confirmedB_sound h.2)
  | .noMatch _, _ => Confirmed.noMatch

/-- Every function body in `fs` carries its confirmations. -/
def programConfirmedB (P : Program) (fs : List Name) : Bool :=
  fs.all fun f =>
    match P.fns f with
    | some d => confirmedB d.body
    | none => true

theorem programConfirmedB_sound {P : Program} {fs : List Name}
    (hcover : ∀ f d, P.fns f = some d → f ∈ fs) (h : programConfirmedB P fs = true) :
    ProgramConfirmed P := by
  intro f d hd
  have hf := List.all_eq_true.mp h f (hcover f d hd)
  simp only [hd] at hf
  exact confirmedB_sound hf

/-- The program with the functions in `fs` and the enums in `es`. -/
def programOf (fs : List (Name × FunDecl)) (es : List (Name × List (Name × Ty))) : Program :=
  { fns := lookup fs, enums := lookup es }

/-- It has no function that is not in the list. -/
theorem programOf_covers {fs : List (Name × FunDecl)} {es : List (Name × List (Name × Ty))} :
    ∀ f d, (programOf fs es).fns f = some d → f ∈ fs.map Prod.fst :=
  fun _ _ h => lookup_mem_keys h

/-! ## What an accepted program keeps

These hold of every `Run`, cut or ended; `Eval.run` makes each `Eval` one. -/

theorem accept_effects_sound {P : Program} {Φ : Name → BEffs} {fs : List Name} {s R U n t st}
    (hcover : ∀ f d, P.fns f = some d → f ∈ fs) (hok : programOkB P Φ fs = true)
    (hc : check P Φ .void [] s = some (R, U)) (h : Run P [] [] s n t st) :
    ∀ ev, ev ∈ t → R.toEffs ev.effect :=
  program_effects_sound (programOkB_sound hcover hok) h (check_sound (Γ := []) hc)

theorem accept_ceilings_sound {P : Program} {Φ : Name → BEffs} {fs : List Name} {s R U n t st}
    (hcover : ∀ f d, P.fns f = some d → f ∈ fs) (hok : programOkB P Φ fs = true)
    (hc : check P Φ .void [] s = some (R, U)) (h : Run P [] [] s n t st) :
    ∀ ev, ev ∈ t → ∀ c, c ∈ ev.ceilings → c.allows ev.effect :=
  program_ceilings_sound (programOkB_sound hcover hok) h (check_sound (Γ := []) hc)

theorem accept_confirmed {P : Program} {fs : List Name} {s n t st}
    (hcover : ∀ f d, P.fns f = some d → f ∈ fs) (hok : programConfirmedB P fs = true)
    (hc : confirmedB s = true) (h : Run P [] [] s n t st) :
    ∀ ev, ev ∈ t → ev.confirmed = true :=
  program_confirmed (programConfirmedB_sound hcover hok) h (confirmedB_sound hc)


/-! ## Value shapes, computed -/

/-- `TyFits`, computed. -/
def tyFitsB : Ty → Ty → Bool
  | .fn _ ts r, .fn _ us r' => allSame ts us && r.same r'
  | .enum e r, .enum e' r' => decide (e = e') && r.all fun x => decide (x ∈ r')
  | .result t e r, .result t' e' r' => tyFitsB t t' && tyFitsB e e' && r.all fun x => decide (x ∈ r')
  | t, t' => t.same t'

theorem tyFitsB_sound : ∀ {t t' : Ty}, tyFitsB t t' = true → TyFits t t'
  | .fn _ _ _, u, h => by
    cases u with
    | fn =>
      simp only [tyFitsB, Bool.and_eq_true] at h
      rw [allSame_sound h.1, Ty.same_sound h.2]
      exact TyFits.fn
    | _ => simp [tyFitsB, Ty.same] at h
  | .enum e r, u, h => by
    cases u with
    | enum e' r' =>
      simp only [tyFitsB, Bool.and_eq_true, decide_eq_true_eq, List.all_eq_true] at h
      obtain ⟨rfl, hr⟩ := h
      exact TyFits.enum hr
    | _ => simp [tyFitsB, Ty.same] at h
  | .result t e r, u, h => by
    cases u with
    | result t' e' r' =>
      simp only [tyFitsB, Bool.and_eq_true, decide_eq_true_eq, List.all_eq_true] at h
      exact TyFits.result (tyFitsB_sound h.1.1) (tyFitsB_sound h.1.2) h.2
    | _ => simp [tyFitsB, Ty.same] at h
  | .pool _, u, h => by
    cases u with
    | pool => rw [Ty.same_sound h]; exact TyFits.refl
    | _ => simp [tyFitsB, Ty.same] at h
  | .base _, u, h => by
    cases u with
    | base => rw [Ty.same_sound h]; exact TyFits.refl
    | _ => simp [tyFitsB, Ty.same] at h

/-- Whether `a` holds a value of type `t`. -/
def argShapedB (Δ : Shapes) (t : Ty) (a : Name) : Bool :=
  match lookup Δ a with
  | some t' => tyFitsB t' t
  | none => false

theorem argShapedB_sound {Δ : Shapes} {t : Ty} {a : Name} (h : argShapedB Δ t a = true) :
    ∃ t', lookup Δ a = some t' ∧ TyFits t' t := by
  unfold argShapedB at h
  split at h
  · rename_i t' ht'
    exact ⟨t', ht', tyFitsB_sound h⟩
  · cases h

def argsShapedB (Δ : Shapes) : List Ty → List Name → Bool
  | [], [] => true
  | t :: ts, a :: as => argShapedB Δ t a && argsShapedB Δ ts as
  | _, _ => false

theorem argsShapedB_sound {Δ : Shapes} :
    ∀ {ts as}, argsShapedB Δ ts as = true → ArgsShaped Δ ts as
  | [], [], _ => ArgsShaped.nil
  | t :: ts, a :: as, h => by
    simp only [argsShapedB, Bool.and_eq_true] at h
    obtain ⟨t', ht', hf⟩ := argShapedB_sound h.1
    exact ArgsShaped.cons ht' hf (argsShapedB_sound h.2)
  | [], _ :: _, h => by simp [argsShapedB] at h
  | _ :: _, [], h => by simp [argsShapedB] at h

/-- The type of a value a `let` binds, if it is shaped. -/
def VExpr.shape (P : Program) (Δ : Shapes) : VExpr → Option Ty
  | .pool p => some (.pool (.prof p))
  | .outcome b => some (Ty.res (.base b) (.base "Str"))
  | .lit b => some (.base b)
  | .ok t e a => if argShapedB Δ t a then some (Ty.res t e) else none
  | .err t e a => if argShapedB Δ e a then some (Ty.res t e) else none
  | .variant e tag (some a) =>
    match P.enums e, P.payload e tag with
    | some vs, some t => if argShapedB Δ t a then some (.enum e (vs.map Prod.fst)) else none
    | _, _ => none
  | .variant e tag none =>
    match P.enums e, P.payload e tag with
    | some vs, some t => if t.same (.base "Void") then some (.enum e (vs.map Prod.fst)) else none
    | _, _ => none

theorem VExpr.shape_sound {P : Program} {Δ : Shapes} {ex : VExpr} {t : Ty} (h : ex.shape P Δ = some t) :
    ValueShaped P Δ ex t := by
  cases ex with
  | pool => cases h; exact .pool
  | outcome => cases h; exact .outcome
  | lit => cases h; exact .lit
  | ok t e a =>
    simp only [VExpr.shape] at h
    split at h
    · rename_i ha
      cases h
      obtain ⟨_, hl, hf⟩ := argShapedB_sound ha
      exact .ok hl hf
    · cases h
  | err t e a =>
    simp only [VExpr.shape] at h
    split at h
    · rename_i ha
      cases h
      obtain ⟨_, hl, hf⟩ := argShapedB_sound ha
      exact .err hl hf
    · cases h
  | variant e tag a =>
    cases a with
    | some a =>
      simp only [VExpr.shape] at h
      split at h
      · rename_i hvs hp
        split at h
        · rename_i ha
          cases h
          obtain ⟨_, hl, hf⟩ := argShapedB_sound ha
          exact .variant hvs hp hl hf
        · cases h
      · cases h
    | none =>
      simp only [VExpr.shape] at h
      split at h
      · rename_i hvs hp
        split at h
        · rename_i hv
          cases h
          rw [Ty.same_sound hv] at hp
          exact .empty hvs hp
        · cases h
      · cases h

def Ty.exhaustedB : Ty → Bool
  | .enum _ rem => rem.isEmpty
  | .result _ _ rem => rem.isEmpty
  | _ => false

theorem Ty.exhaustedB_sound : ∀ {t : Ty}, t.exhaustedB = true → t.exhausted
  | .enum _ rem, h => by simpa [Ty.exhaustedB, Ty.exhausted] using h
  | .result _ _ rem, h => by simpa [Ty.exhaustedB, Ty.exhausted] using h
  | .fn _ _ _, h => by simp [Ty.exhaustedB] at h
  | .pool _, h => by simp [Ty.exhaustedB] at h
  | .base _, h => by simp [Ty.exhaustedB] at h

/-- `ReturnShaped`, computed. -/
def returnShapedB (t T : Ty) : Bool :=
  tyFitsB t T || match T with
    | .result t' _ rem => !t.kind.isResult && decide ("Ok" ∈ rem) && tyFitsB t t'
    | _ => false

theorem returnShapedB_sound {t T : Ty} (h : returnShapedB t T = true) : ReturnShaped t T := by
  rcases Bool.or_eq_true_iff.mp h with h | h
  · exact .same (tyFitsB_sound h)
  · split at h
    · simp only [Bool.and_eq_true, Bool.not_eq_true', decide_eq_true_eq] at h
      exact .wrapped h.1.1 h.1.2 (tyFitsB_sound h.2)
    · cases h

/-- `Ends`, computed. -/
def endsB (T : Ty) (body : Stmt) : Bool :=
  (T.same .void || body.gives) && match T with
    | .result _ e rem => e.same (.base "Str") && decide ("Err" ∈ rem)
    | _ => true

theorem endsB_sound {T : Ty} {body : Stmt} (h : endsB T body = true) : Ends T body := by
  simp only [endsB, Bool.and_eq_true, Bool.or_eq_true] at h
  refine ⟨h.1.imp Ty.same_sound id, ?_⟩
  intro t e rem hT
  subst hT
  simp only [Bool.and_eq_true, decide_eq_true_eq] at h
  exact ⟨Ty.same_sound h.2.1, h.2.2⟩

/-- The shape rule, as a function. -/
def shapedB (P : Program) : Ty → Shapes → Stmt → Bool
  | _, _, .op _ => true
  | T, Δ, .ret T' a =>
    T'.same T && match lookup Δ a with
      | some t => returnShapedB t T
      | none => false
  | T, Δ, .seq s₁ s₂ => shapedB P T Δ s₁ && shapedB P T Δ s₂
  | T, Δ, .choice s₁ s₂ => shapedB P T Δ s₁ && shapedB P T Δ s₂
  | T, Δ, .loop s => shapedB P T Δ s
  | T, Δ, .letClosure x k ps r body rest =>
    shapedB P r (ps ++ ((x, .fn k ps.types r) :: Δ)) body && endsB r body &&
      shapedB P T ((x, .fn k ps.types r) :: Δ) rest
  | T, Δ, .letAlias x k y rest =>
    match lookup Δ y with
    | some t => decide (t.ceiling = k) && shapedB P T ((x, t) :: Δ) rest
    | none => false
  | T, Δ, .callClosure x g args ts r rest =>
    match lookup Δ g with
    | some (.fn _ us r') => allSame us ts && r'.same r && argsShapedB Δ ts args && shapedB P T ((x, r) :: Δ) rest
    | _ => false
  | T, Δ, .callFun x f args inst rest =>
    match P.fns f with
    | some d =>
      argsShapedB Δ (d.params.types.map (Ty.subst (instFun inst))) args &&
        shapedB P T ((x, d.ret.subst (instFun inst)) :: Δ) rest
    | none => false
  | T, Δ, .letVal x ex rest =>
    match ex.shape P Δ with
    | some t => shapedB P T ((x, t) :: Δ) rest
    | none => false
  | T, Δ, .tryOk x ty y rest =>
    match lookup Δ y with
    | some (.result t _ _) => tyFitsB t ty && shapedB P T ((x, ty) :: Δ) rest
    | _ => false
  | T, Δ, .matchTag y tag z s₁ s₂ =>
    match lookup Δ y with
    | some t =>
      match armType P t tag with
      | some pt => shapedB P T ((z, pt) :: Δ) s₁ && shapedB P T ((y, t.without tag) :: Δ) s₂
      | none => false
    | none => false
  | _, Δ, .noMatch y =>
    match lookup Δ y with
    | some t => t.exhaustedB
    | none => false

theorem shapedB_sound {P : Program} : ∀ {s T Δ}, shapedB P T Δ s = true → Shaped P T Δ s := by
  intro s
  induction s with
  | op o => intro _ _ _; exact Shaped.op
  | ret T' a =>
    intro T Δ h
    simp only [shapedB, Bool.and_eq_true] at h
    obtain ⟨hT, h⟩ := h
    rw [Ty.same_sound hT]
    split at h
    · rename_i t ht
      exact Shaped.ret ht (returnShapedB_sound h)
    · cases h
  | seq s₁ s₂ ih₁ ih₂ =>
    intro T Δ h
    simp only [shapedB, Bool.and_eq_true] at h
    exact Shaped.seq (ih₁ h.1) (ih₂ h.2)
  | choice s₁ s₂ ih₁ ih₂ =>
    intro T Δ h
    simp only [shapedB, Bool.and_eq_true] at h
    exact Shaped.choice (ih₁ h.1) (ih₂ h.2)
  | loop body ih =>
    intro T Δ h
    exact Shaped.loop (ih h)
  | letClosure x k ps r body rest ihb ihr =>
    intro T Δ h
    simp only [shapedB, Bool.and_eq_true] at h
    exact Shaped.letClosure (ihb h.1.1) (endsB_sound h.1.2) (ihr h.2)
  | letAlias x k y rest ih =>
    intro T Δ h
    simp only [shapedB] at h
    split at h
    · rename_i t ht
      simp only [Bool.and_eq_true, decide_eq_true_eq] at h
      exact Shaped.letAlias ht h.1 (ih h.2)
    · cases h
  | callClosure x g args ts r rest ih =>
    intro T Δ h
    simp only [shapedB] at h
    split at h
    · rename_i us r' hx
      simp only [Bool.and_eq_true] at h
      rw [allSame_sound h.1.1.1, Ty.same_sound h.1.1.2] at hx
      exact Shaped.callClosure hx (argsShapedB_sound h.1.2) (ih h.2)
    · cases h
  | callFun x f args inst rest ih =>
    intro T Δ h
    simp only [shapedB] at h
    split at h
    · rename_i d hd
      simp only [Bool.and_eq_true] at h
      exact Shaped.callFun hd (argsShapedB_sound h.1) (ih h.2)
    · cases h
  | letVal x ex rest ih =>
    intro T Δ h
    simp only [shapedB] at h
    split at h
    · rename_i t ht
      exact Shaped.letVal (VExpr.shape_sound ht) (ih h)
    · cases h
  | tryOk x ty y rest ih =>
    intro T Δ h
    simp only [shapedB] at h
    split at h
    · rename_i t e rem hy
      simp only [Bool.and_eq_true] at h
      exact Shaped.tryOk hy (tyFitsB_sound h.1) (ih h.2)
    · cases h
  | matchTag y tag z s₁ s₂ ih₁ ih₂ =>
    intro T Δ h
    simp only [shapedB] at h
    split at h
    · rename_i t ht
      split at h
      · rename_i pt hpt
        simp only [Bool.and_eq_true] at h
        exact Shaped.matchTag ht hpt (ih₁ h.1) (ih₂ h.2)
      · cases h
    · cases h
  | noMatch y =>
    intro T Δ h
    simp only [shapedB] at h
    split at h
    · rename_i t ht
      exact Shaped.noMatch ht (Ty.exhaustedB_sound h)
    · cases h

/-- Every function body in `fs` is shaped. -/
def programShapedB (P : Program) (fs : List Name) : Bool :=
  fs.all fun f =>
    match P.fns f with
    | some d => shapedB P d.ret d.params d.body && endsB d.ret d.body
    | none => true

theorem programShapedB_sound {P : Program} {fs : List Name}
    (hcover : ∀ f d, P.fns f = some d → f ∈ fs) (h : programShapedB P fs = true) : ShapeOk P := by
  intro f d hd
  have hf := List.all_eq_true.mp h f (hcover f d hd)
  simp only [hd] at hf
  exact ⟨shapedB_sound (Bool.and_eq_true_iff.mp hf).1, endsB_sound (Bool.and_eq_true_iff.mp hf).2⟩

theorem accept_shapes_sound {P : Program} {fs : List Name} {s : Stmt}
    (hcover : ∀ f d, P.fns f = some d → f ∈ fs) (hok : programShapedB P fs = true)
    (hs : shapedB P .void [] s = true) : ¬ Stuck P [] s :=
  program_shapes_sound (programShapedB_sound hcover hok) (shapedB_sound hs)

/-- Run on any fuel with any choices, it ends or is still running. -/
theorem accept_progress {P : Program} {fs : List Name} {s : Stmt}
    (hcover : ∀ f d, P.fns f = some d → f ∈ fs) (hok : programShapedB P fs = true)
    (hs : shapedB P .void [] s = true) (n : Nat) (ch : List Bool) :
    (∃ t e left ch', interp P n ch [] [] s = .ended t e left ch' ∧ Eval P [] [] s t e) ∨
    (∃ t, interp P n ch [] [] s = .running t ∧ Run P [] [] s n t .cut) :=
  program_progress (programShapedB_sound hcover hok) (shapedB_sound hs) n ch

/-! ## Signatures -/

/-- One round of computing each function's effect from its body. -/
def sigStep (P : Program) (Φ : Name → BEffs) (f : Name) : BEffs :=
  match P.fns f with
  | some d =>
    match check P Φ d.ret (cparamCtx 0 d.params) d.body with
    | some (R, _) => R
    | none => BEffs.none
  | none => BEffs.none

/-- The effects of each function, by iterating from nothing. Each round
that changes anything adds at least one of three flags to one function, so
`3 * n + 1` rounds reach the fixed point the Rust checker computes; whether
it was reached is not assumed, since `programOkB` checks the result. -/
def signature (P : Program) (fs : List Name) : Name → BEffs :=
  (List.range (3 * fs.length + 1)).foldl (fun Φ _ => sigStep P Φ) (fun _ => BEffs.none)

/-! ## A program that never ends

`fn wipe() { delete ... confirm physical_key; wipe() }`, called once. If
nothing fails it goes on for ever, so it has no `Eval` but the ones where a
call fails, and theorems about those alone would say nothing of the rest.
Its `Run`s delete as often as you like, and the theorems hold of those. -/

def endlessMain : Stmt := .callFun "done" "wipe" [] [] (.op .retrieve)

def endlessFns : List (Name × FunDecl) :=
  [("wipe", { params := [], ret := .void, body := .seq (.op (.delete true)) endlessMain })]

def endless : Program := programOf endlessFns []

/-- The checker accepts it, and reports that it deletes and does nothing
else. -/
theorem endless_accepted :
    programOkB endless (signature endless ["wipe"]) ["wipe"] = true ∧
    programConfirmedB endless ["wipe"] = true ∧ confirmedB endlessMain = true ∧
    programShapedB endless ["wipe"] = true ∧
    shapedB endless .void [] endlessMain = true ∧
    check endless (signature endless ["wipe"]) .void [] endlessMain = some (⟨false, false, true⟩, []) := by
  decide

/-- If nothing fails, for which the choices are the empty list, it is still
running however much fuel it is given. -/
theorem endless_never_ends (n : Nat) :
    ∃ t, interp endless n [] [] [] endlessMain = .running t := by
  have go : ∀ {n ρ cs s}, interp endless (n + 1) [] ρ cs s = proceed endless n [] ρ cs s := by
    intro n ρ cs s
    rw [interp]
    rfl
  induction n using Nat.strongRecOn with
  | _ n ih =>
  match n with
  | 0 => exact ⟨_, by rw [interp]⟩
  | n + 1 =>
    have call : interp endless (n + 1) [] [] [] endlessMain =
        (interp endless n [] [] [] (.seq (.op (.delete true)) endlessMain)).bind .void fun v left ch =>
          interp endless (min left n) ch [("done", v)] [] (.op .retrieve) := by
      rw [go, endlessMain, proceed]
      rfl
    rw [call]
    match n with
    | 0 => exact ⟨_, by rw [interp]; rfl⟩
    | n + 1 =>
      rw [go, proceed]
      match n with
      | 0 => exact ⟨_, by rw [interp]; rfl⟩
      | n + 1 =>
        obtain ⟨t, h⟩ := ih n (by omega)
        refine ⟨⟨.destructive, true, []⟩ :: t, ?_⟩
        rw [go, proceed]
        simp only [Op.effect, List.headD_nil, List.tail_nil, Outcome.andThen]
        rw [Nat.min_eq_left (Nat.le_succ n), h]
        rfl

/-- For every `n` it has a run that has deleted `n` times and goes on. Each
delete carried its confirmation and has an effect the checker reported, by
the theorems above. -/
theorem endless_deletes (n : Nat) :
    ∃ t, Run endless [] [] endlessMain (3 * n) t .cut ∧ t.length = n ∧
      ∀ ev, ev ∈ t → ev.effect = .destructive ∧ ev.confirmed = true ∧
        (⟨false, false, true⟩ : BEffs).toEffs ev.effect := by
  have run : ∀ n, ∃ t, Run endless [] [] endlessMain (3 * n) t .cut ∧ t.length = n ∧
      ∀ ev, ev ∈ t → ev.effect = .destructive := by
    intro n
    induction n with
    | zero => exact ⟨[], .cut, rfl, fun _ h => by cases h⟩
    | succ n ih =>
      obtain ⟨t, hr, hlen, heff⟩ := ih
      have hbody := Run.seq (Run.opEffect (P := endless) (ρ := []) (cs := []) (o := .delete true) rfl) hr
      have hcall := Run.callFunCut (P := endless) (ρ := []) (x := "done") (f := "wipe") (args := []) (inst := [])
        (rest := .op .retrieve) rfl .nil .nil hbody trivial
      rw [show 1 + 3 * n + 1 + 1 = 3 * (n + 1) by omega] at hcall
      refine ⟨_, hcall, congrArg (· + 1) hlen, fun ev hev => ?_⟩
      rcases List.mem_cons.mp hev with rfl | hev
      · rfl
      · exact heff ev hev
  obtain ⟨hok, hconf, hmain, _, _, hcheck⟩ := endless_accepted
  obtain ⟨t, hr, hlen, heff⟩ := run n
  exact ⟨t, hr, hlen, fun ev hev => ⟨heff ev hev,
    accept_confirmed programOf_covers hconf hmain hr ev hev,
    accept_effects_sound programOf_covers hok hcheck hr ev hev⟩⟩

end NucleScript
