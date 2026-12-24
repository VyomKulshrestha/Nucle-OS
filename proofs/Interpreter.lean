import NucleScriptCore

/-!
# An interpreter Lean can run

`Stuck` in `NucleScriptCore` lists the ways a run can fail. A list can miss
one, and then "never stuck" would promise less than it seems to. `interp`
runs a statement and has to answer something for every statement in every
environment: it ended, it is stuck, or it ran out of fuel and was still
running. `interp_means` proves each answer right: ended is an `Eval`, stuck
is a `Stuck`, and still running is a `Run` that has begun as many statements
as there was fuel. A failure missing from the list would leave the
interpreter with a statement it could not answer for, and no proof. That is
completeness for the core's own rules. What a program is given to handle is
no failure in this sense: a store that did not work, or a function that
failed on the way.

A run may take either side of a branch, go round a loop again or leave it,
find that a store or delete worked or not, and fail at any statement. The
interpreter reads these choices from a list. `interp_more_fuel` shows that a list of choices
is one run, which more fuel carries further. `interp_ended_iff`,
`interp_running_iff` and `interp_stuck_iff` show that the choices reach
every `Eval`, every cut `Run` and every `Stuck`, so what holds of the
interpreter for any choices and any fuel holds of every run.
-/

namespace NucleScript

/-! ## The checks a run makes, computed -/

/-- `Conforms`, computed. -/
def conformsB : Ty → Val → Bool
  | .fn _ ts r, .closure _ ps r' _ _ _ => agrees ts ps.types && r.agree r'
  | .pool (.prof p), .pool q => decide (p = q)
  | .pool (.var _), .pool _ => true
  | .base b, .base c => decide (b = c)
  | .result t _ rem, .ok v => decide ("Ok" ∈ rem) && conformsB t v
  | .result _ e rem, .err v => decide ("Err" ∈ rem) && conformsB e v
  | .enum e rem, .variant e' tag _ => decide (e = e') && decide (tag ∈ rem)
  | _, _ => false

theorem conformsB_iff (t : Ty) (v : Val) : conformsB t v = true ↔ Conforms t v := by
  fun_induction conformsB t v with
  | case5 t _ rem v ih => simp only [Conforms, Bool.and_eq_true, decide_eq_true_eq, ih]
  | case6 _ e rem v ih => simp only [Conforms, Bool.and_eq_true, decide_eq_true_eq, ih]
  | _ => simp_all [Conforms]

/-- `ArgsConform`, computed. -/
def argsConformB (ρ : Env) : List Ty → List Name → Bool
  | [], [] => true
  | t :: ts, a :: as =>
    match lookup ρ a with
    | some v => conformsB t v && argsConformB ρ ts as
    | none => false
  | _, _ => false

theorem argsConformB_iff (ρ : Env) : ∀ ts as, argsConformB ρ ts as = true ↔ ArgsConform ρ ts as
  | [], [] => ⟨fun _ => .nil, fun _ => rfl⟩
  | [], _ :: _ => ⟨fun h => (by cases h), fun h => (by cases h)⟩
  | _ :: _, [] => ⟨fun h => (by cases h), fun h => (by cases h)⟩
  | t :: ts, a :: as => by
    simp only [argsConformB]
    cases hl : lookup ρ a with
    | none =>
      refine ⟨fun h => (by cases h), fun h => ?_⟩
      cases h with
      | cons hl' _ _ => rw [hl] at hl'; cases hl'
    | some v =>
      simp only [Bool.and_eq_true, conformsB_iff, argsConformB_iff ρ ts as]
      refine ⟨fun h => .cons hl h.1 h.2, fun h => ?_⟩
      cases h with
      | cons hl' hc hr => rw [hl] at hl'; cases hl'; exact ⟨hc, hr⟩

/-- `BindArgs`, computed. -/
def bindArgs (ρ : Env) : Params → List Name → Option Env
  | [], [] => some []
  | (p, t) :: ps, a :: as =>
    match lookup ρ a, bindArgs ρ ps as with
    | some v, some ρf => some ((p, v.underCeiling t.ceiling) :: ρf)
    | _, _ => none
  | _, _ => none

theorem bindArgs_iff (ρ : Env) : ∀ ps as ρf, bindArgs ρ ps as = some ρf ↔ BindArgs ρ ps as ρf
  | [], [], ρf => by
    refine ⟨fun h => ?_, fun h => ?_⟩
    · cases h; exact .nil
    · cases h; rfl
  | [], _ :: _, _ => ⟨fun h => (by cases h), fun h => (by cases h)⟩
  | _ :: _, [], _ => ⟨fun h => (by cases h), fun h => (by cases h)⟩
  | (p, t) :: ps, a :: as, ρf => by
    simp only [bindArgs]
    refine ⟨fun h => ?_, fun h => ?_⟩
    · split at h
      · rename_i v ρr hl hr
        cases h
        exact .cons hl ((bindArgs_iff ρ ps as ρr).mp hr)
      · cases h
    · cases h with
      | cons hl hr =>
        rw [hl, (bindArgs_iff ρ ps as _).mpr hr]

theorem BindArgs.length {ρ ps as ρf} (h : BindArgs ρ ps as ρf) : as.length = ps.length := by
  induction h with
  | nil => rfl
  | cons _ _ ih => simp only [List.length_cons, ih]

theorem ArgsConform.length {ρ ts as} (h : ArgsConform ρ ts as) : as.length = ts.length := by
  induction h with
  | nil => rfl
  | cons _ _ _ ih => simp only [List.length_cons, ih]

theorem agrees_length : ∀ {ts us : List Ty}, agrees ts us = true → ts.length = us.length
  | [], [], _ => rfl
  | [], _ :: _, h => by simp [agrees] at h
  | _ :: _, [], h => by simp [agrees] at h
  | _ :: ts, _ :: us, h => by
    simp only [agrees, Bool.and_eq_true] at h
    simp only [List.length_cons, agrees_length h.2]

theorem Params.types_length (ps : Params) : ps.types.length = ps.length := List.length_map ..

/-- Arguments that have values bind to as many parameters. -/
theorem bindArgs_some {ρ ts as} (h : ArgsConform ρ ts as) :
    ∀ {ps : Params}, as.length = ps.length → ∃ ρf, BindArgs ρ ps as ρf := by
  induction h with
  | nil =>
    intro ps hps
    cases ps with
    | nil => exact ⟨_, .nil⟩
    | cons _ _ => cases hps
  | cons hl _ _ ih =>
    intro ps hps
    cases ps with
    | nil => cases hps
    | cons p ps =>
      obtain ⟨_, hr⟩ := ih (Nat.succ.inj hps)
      exact ⟨_, .cons hl hr⟩

/-- The value a `VExpr` gives, if it has one; `worked` is whether the
operation did. -/
def VExpr.value (P : Program) (ρ : Env) (worked : Bool) : VExpr → Option Val
  | .pool p => some (.pool p)
  | .outcome b => some (if worked then .ok (.base b) else .err (.base "Str"))
  | .lit b => some (.base b)
  | .ok t _ a => (lookup ρ a).map fun v => .ok (v.underCeiling t.ceiling)
  | .err _ e a => (lookup ρ a).map fun v => .err (v.underCeiling e.ceiling)
  | .variant e tag (some a) =>
    match P.payload e tag, lookup ρ a with
    | some t, some v => some (.variant e tag (v.underCeiling t.ceiling))
    | _, _ => none
  | .variant e tag none => (P.payload e tag).map fun _ => .variant e tag (.base "Void")

theorem VExpr.value_evalV {P ρ worked v} {ex : VExpr} (h : ex.value P ρ worked = some v) : EvalV P ρ ex v := by
  cases ex with
  | pool => cases h; exact .pool
  | outcome => cases worked <;> cases h <;> first | exact .outcomeOk | exact .outcomeErr
  | lit => cases h; exact .lit
  | ok t e a =>
    simp only [VExpr.value, Option.map_eq_some_iff] at h
    obtain ⟨_, hl, rfl⟩ := h
    exact .ok hl
  | err t e a =>
    simp only [VExpr.value, Option.map_eq_some_iff] at h
    obtain ⟨_, hl, rfl⟩ := h
    exact .err hl
  | variant e tag a =>
    cases a with
    | some a =>
      simp only [VExpr.value] at h
      split at h
      · rename_i hp hl
        cases h
        exact .variant hp hl
      · cases h
    | none =>
      simp only [VExpr.value, Option.map_eq_some_iff] at h
      obtain ⟨_, hp, rfl⟩ := h
      exact .empty hp

theorem EvalV.value {P ρ ex v} (h : EvalV P ρ ex v) : ∃ worked, ex.value P ρ worked = some v := by
  cases h with
  | pool => exact ⟨true, rfl⟩
  | outcomeOk => exact ⟨true, rfl⟩
  | outcomeErr => exact ⟨false, rfl⟩
  | lit => exact ⟨true, rfl⟩
  | ok hl => exact ⟨true, by rw [VExpr.value, hl]; rfl⟩
  | err hl => exact ⟨true, by rw [VExpr.value, hl]; rfl⟩
  | variant hp hl => exact ⟨true, by rw [VExpr.value, hp, hl]⟩
  | empty hp => exact ⟨true, by rw [VExpr.value, hp]; rfl⟩

/-- Whether there is a value does not depend on whether an operation worked. -/
theorem VExpr.value_none {P ρ worked} {ex : VExpr} (h : ex.value P ρ worked = none) : ∀ v, ¬ EvalV P ρ ex v := by
  intro v hv
  cases hv with
  | pool => cases h
  | outcomeOk => cases h
  | outcomeErr => cases h
  | lit => cases h
  | ok hl => rw [VExpr.value, hl] at h; cases h
  | err hl => rw [VExpr.value, hl] at h; cases h
  | variant hp hl => rw [VExpr.value, hp, hl] at h; cases h
  | empty hp => rw [VExpr.value, hp] at h; cases h

theorem Ty.ceiling_of_agree {t u : Ty} (h : t.agree u = true) : t.ceiling = u.ceiling := by
  have hk := Ty.kind_of_agree h
  cases hu : u.kind.isClosure with
  | false => rw [Ty.ceiling_data hu, Ty.ceiling_data (by rw [hk]; exact hu)]
  | true =>
    cases hc : u.kind with
    | closure c => rw [Ty.ceiling_of_kind hc, Ty.ceiling_of_kind (hk.trans hc)]
    | _ => rw [hc] at hu; cases hu

/-! ## The interpreter -/

/-- What running a statement gives, with the events performed: it ended, as
`e` says, leaving some fuel and choices unused; it reached something
it cannot do; or the fuel ran out while it was running. -/
inductive Outcome where
  | ended (t : List Event) (e : End) (fuel : Nat) (ch : List Bool)
  | stuck (t : List Event)
  | running (t : List Event)

/-- With the events `t` performed before. -/
def Outcome.after (t : List Event) : Outcome → Outcome
  | .ended t' e fuel ch => .ended (t ++ t') e fuel ch
  | .stuck t' => .stuck (t ++ t')
  | .running t' => .running (t ++ t')

/-- What follows a statement runs only if it went through, on the fuel and
choices left. -/
def Outcome.andThen (r : Outcome) (next : Nat → List Bool → Outcome) : Outcome :=
  match r with
  | .ended t .went fuel ch => (next fuel ch).after t
  | r => r

/-- What follows a call to a body that returns a `T` runs with the value it
got back. The call fails if there is none, and is stuck at one that is not a
`T`, unless the fuel runs out first. -/
def Outcome.bind (r : Outcome) (T : Ty) (next : Val → Nat → List Bool → Outcome) : Outcome :=
  match r with
  | .ended t e fuel ch =>
    match e.value T with
    | some v => if conformsB T v then (next v fuel ch).after t else if fuel = 0 then .running t else .stuck t
    | none => .ended t .failed fuel ch
  | r => r

mutual
/-- Runs a statement on `fuel`, one unit for each statement it begins,
taking its choices from `ch`. The first one read for a statement is whether
the function fails there: `true` if it does. A list that runs out reads as
`false` from there on, so with no choices left nothing fails. -/
def interp (P : Program) (fuel : Nat) (ch : List Bool) (ρ : Env) (cs : List Ceiling) (s : Stmt) :
    Outcome :=
  match fuel with
  | 0 => .running []
  | n + 1 => if ch.headD false then .ended [] .failed n ch.tail else proceed P n ch.tail ρ cs s
termination_by 2 * fuel
decreasing_by all_goals omega

/-- Goes on with a statement that did not fail, with `n` units of fuel left
for the ones it runs. The next choice read, by the statements that have one,
is `true` for an operation that failed before it had an effect, for the
first side of a branch, for one more pass of a loop, and for a store or
delete whose value is an `Ok`. (`min left n` is `left`, what the first part
left of its fuel; written so, Lean sees that the fuel goes down.) -/
def proceed (P : Program) (n : Nat) (ch : List Bool) (ρ : Env) (cs : List Ceiling) (s : Stmt) :
    Outcome :=
  match s with
  | .op o =>
    match o.effect, ch.headD false with
    | some e, false => .ended [⟨e, o.confirmed, cs⟩] .went n ch.tail
    | _, _ => .ended [] .went n ch.tail
  | .ret T a =>
    match lookup ρ a with
    | some v => .ended [] (.gave (T.wrap v)) n ch
    | none => .stuck []
  | .seq s₁ s₂ =>
    (interp P n ch ρ cs s₁).andThen fun left ch => interp P (min left n) ch ρ cs s₂
  | .choice s₁ s₂ =>
    if ch.headD false then interp P n ch.tail ρ cs s₁ else interp P n ch.tail ρ cs s₂
  | .loop body =>
    if ch.headD false then
      (interp P n ch.tail ρ cs body).andThen fun left ch => interp P (min left n) ch ρ cs (.loop body)
    else .ended [] .went n ch.tail
  | .letClosure x k ps r body rest =>
    interp P n ch ((x, .closure (some x) ps r body ρ k.toList) :: ρ) cs rest
  | .letAlias x k y rest =>
    match lookup ρ y with
    | some v => interp P n ch ((x, v.underCeiling k) :: ρ) cs rest
    | none => .stuck []
  | .callClosure x g args ts r rest =>
    match lookup ρ g with
    | some (.closure own ps r' body ρ' ks) =>
      if agrees ts ps.types && r.agree r' then
        if argsConformB ρ ts args then
          match bindArgs ρ ps args with
          | some ρa =>
            (interp P n ch (ρa ++ (selfEnv own (.closure own ps r' body ρ' ks) ++ ρ')) (ks ++ cs) body).bind r'
              fun v left ch => interp P (min left n) ch ((x, v.underCeiling r.ceiling) :: ρ) cs rest
          | none => .stuck []
        else .stuck []
      else .stuck []
    | _ => .stuck []
  | .callFun x f args _ rest =>
    match P.fns f with
    | some d =>
      if argsConformB ρ d.params.types args then
        match bindArgs ρ d.params args with
        | some ρf =>
          (interp P n ch ρf cs d.body).bind d.ret
            fun v left ch => interp P (min left n) ch ((x, v.underCeiling d.ret.ceiling) :: ρ) cs rest
        | none => .stuck []
      else .stuck []
    | none => .stuck []
  | .letVal x ex rest =>
    match ex.value P ρ (ch.headD false) with
    | some v => interp P n ch.tail ((x, v) :: ρ) cs rest
    | none => .stuck []
  | .tryOk x ty y rest =>
    match lookup ρ y with
    | some (.ok v) => if conformsB ty v then interp P n ch ((x, v.underCeiling ty.ceiling) :: ρ) cs rest else .stuck []
    | some (.err _) => .ended [] .failed n ch
    | _ => .stuck []
  | .matchTag y tag z s₁ s₂ =>
    match lookup ρ y with
    | some v =>
      match v.tagOf with
      | some (tag', pv) =>
        if tag' = tag then interp P n ch ((z, pv) :: ρ) cs s₁ else interp P n ch ((y, v) :: ρ) cs s₂
      | none => .stuck []
    | none => .stuck []
  | .noMatch _ => .stuck []
termination_by 2 * n + 1
decreasing_by all_goals omega
end

theorem interp_fails {P n ch ρ cs s} :
    interp P (n + 1) (true :: ch) ρ cs s = .ended [] .failed n ch := by
  rw [interp]
  rfl

theorem interp_proceeds {P n ch ρ cs s} :
    interp P (n + 1) (false :: ch) ρ cs s = proceed P n ch ρ cs s := by
  rw [interp]
  rfl

/-! ## Every answer is right -/

/-- What an outcome claims about running `s` on `n` units of fuel. A run
still going has begun exactly `n` statements, so running out of fuel cannot
hide a failure for long: a call that got back what is not of its type with the
last of the fuel is stuck with one unit more. -/
def Outcome.Means (P : Program) (ρ : Env) (cs : List Ceiling) (s : Stmt) (n : Nat) : Outcome → Prop
  | .ended t e left _ => ∃ k, n = k + left ∧ Run P ρ cs s k t (.ended e)
  | .stuck t => Stuck P ρ s ∧ ∃ k, k < n ∧ Run P ρ cs s k t .cut
  | .running t => Run P ρ cs s n t .cut

/-- A statement whose run is the run of one other statement. -/
theorem Outcome.Means.step {P ρ cs s ρ' cs' s' n r} (h : Outcome.Means P ρ' cs' s' n r)
    (hrun : ∀ {k t st}, Run P ρ' cs' s' k t st → Run P ρ cs s (k + 1) t st)
    (hstuck : Stuck P ρ' s' → Stuck P ρ s) : Outcome.Means P ρ cs s (n + 1) r := by
  cases r with
  | ended t e left ch =>
    obtain ⟨k, hk, hr⟩ := h
    exact ⟨k + 1, by omega, hrun hr⟩
  | stuck t =>
    obtain ⟨hs, k, hk, hr⟩ := h
    exact ⟨hstuck hs, k + 1, Nat.succ_lt_succ hk, hrun hr⟩
  | running t => exact hrun h

/-- Something that runs a first part and may go on with a second. -/
theorem Outcome.Means.next {P ρ cs s ρ₁ cs₁ s₁ ρ₂ cs₂ s₂ k n left t e r} (hr : Run P ρ₁ cs₁ s₁ k t (.ended e))
    (hk : n = k + left) (h : Outcome.Means P ρ₂ cs₂ s₂ left r)
    (hgo : ∀ {k₂ t₂ st}, Run P ρ₂ cs₂ s₂ k₂ t₂ st → Run P ρ cs s (k + k₂ + 1) (t ++ t₂) st)
    (hstuck : Eval P ρ₁ cs₁ s₁ t e → Stuck P ρ₂ s₂ → Stuck P ρ s) :
    Outcome.Means P ρ cs s (n + 1) (r.after t) := by
  cases r with
  | ended t' e' left' ch' =>
    obtain ⟨k', hk', hr'⟩ := h
    exact ⟨k + k' + 1, by omega, hgo hr'⟩
  | stuck t' =>
    obtain ⟨hs, k', hk', hr'⟩ := h
    exact ⟨hstuck (hr.eval_of e rfl) hs, k + k' + 1, by omega, hgo hr'⟩
  | running t' =>
    have hn1 : n + 1 = k + left + 1 := by omega
    simp only [Outcome.after, Outcome.Means, hn1]
    exact hgo h

/-- Two statements in a row: a `seq`, or a loop's body and the loop again. -/
theorem Outcome.Means.andThen {P ρ cs s₁ s₂ s n r next} (h₁ : Outcome.Means P ρ cs s₁ n r)
    (h₂ : ∀ left ch, left ≤ n → Outcome.Means P ρ cs s₂ left (next left ch))
    (hseq : ∀ {k₁ k₂ t₁ t₂ st}, Run P ρ cs s₁ k₁ t₁ (.ended .went) → Run P ρ cs s₂ k₂ t₂ st →
      Run P ρ cs s (k₁ + k₂ + 1) (t₁ ++ t₂) st)
    (hstop : ∀ {k t st}, Run P ρ cs s₁ k t st → st ≠ .ended .went → Run P ρ cs s (k + 1) t st)
    (hleft : Stuck P ρ s₁ → Stuck P ρ s)
    (hright : ∀ {t}, Eval P ρ cs s₁ t .went → Stuck P ρ s₂ → Stuck P ρ s) :
    Outcome.Means P ρ cs s (n + 1) (r.andThen next) := by
  cases r with
  | ended t e left ch =>
    obtain ⟨k, hk, hr⟩ := h₁
    cases e with
    | went => exact Outcome.Means.next hr hk (h₂ left ch (by omega)) (hseq hr) hright
    | failed => exact ⟨k + 1, by omega, hstop hr (Status.ended_ne fun h => by cases h)⟩
    | gave v => exact ⟨k + 1, by omega, hstop hr (Status.ended_ne fun h => by cases h)⟩
  | stuck t =>
    obtain ⟨hs, k, hk, hr⟩ := h₁
    exact ⟨hleft hs, k + 1, Nat.succ_lt_succ hk, hstop hr Status.cut_ne⟩
  | running t => exact hstop h₁ Status.cut_ne

/-- A call, and what follows it with the value it got. -/
theorem Outcome.Means.bind {P ρ cs s ρ' cs' body T x rest n r next}
    (h₁ : Outcome.Means P ρ' cs' body n r)
    (h₂ : ∀ v left ch, left ≤ n → Outcome.Means P ((x, v.underCeiling (Ty.ceiling T)) :: ρ) cs rest left (next v left ch))
    (hgo : ∀ {k₁ k₂ t₁ t₂ e v st}, Run P ρ' cs' body k₁ t₁ (.ended e) → e.value T = some v → Conforms T v →
      Run P ((x, v.underCeiling T.ceiling) :: ρ) cs rest k₂ t₂ st → Run P ρ cs s (k₁ + k₂ + 1) (t₁ ++ t₂) st)
    (hfails : ∀ {k t e}, Run P ρ' cs' body k t (.ended e) → e.value T = none → Run P ρ cs s (k + 1) t (.ended .failed))
    (hcut : ∀ {k t st}, Run P ρ' cs' body k t st → st.halts T → Run P ρ cs s (k + 1) t .cut)
    (hbody : Stuck P ρ' body → Stuck P ρ s)
    (hodd : ∀ {t e v}, Eval P ρ' cs' body t e → e.value T = some v → ¬ Conforms T v → Stuck P ρ s)
    (hrest : ∀ {t e v}, Eval P ρ' cs' body t e → e.value T = some v → Conforms T v →
      Stuck P ((x, v.underCeiling T.ceiling) :: ρ) rest → Stuck P ρ s) :
    Outcome.Means P ρ cs s (n + 1) (r.bind T next) := by
  cases r with
  | ended t e left ch =>
    obtain ⟨k, hk, hr⟩ := h₁
    simp only [Outcome.bind]
    cases hv : e.value T with
    | none => exact ⟨k + 1, by omega, hfails hr hv⟩
    | some v =>
      simp only
      split
      · rename_i hc
        have hc := (conformsB_iff _ _).mp hc
        exact Outcome.Means.next hr hk (h₂ v left ch (by omega)) (hgo hr hv hc) (fun he => hrest he hv hc)
      · rename_i hc
        have hc : ¬ Conforms T v := fun h => hc ((conformsB_iff _ _).mpr h)
        have hcall := hcut hr ⟨v, hv, hc⟩
        split
        · rename_i hl
          subst hl
          subst hk
          exact hcall
        · exact ⟨hodd (hr.eval_of e rfl) hv hc, k + 1, by omega, hcall⟩
  | stuck t =>
    obtain ⟨hs, k, hk, hr⟩ := h₁
    exact ⟨hbody hs, k + 1, Nat.succ_lt_succ hk, hcut hr trivial⟩
  | running t => exact hcut h₁ trivial

/-- A statement stuck where it stands. -/
theorem Outcome.Means.here {P ρ cs s n} (h : Stuck P ρ s) :
    Outcome.Means P ρ cs s (n + 1) (.stuck []) :=
  ⟨h, 0, Nat.succ_pos _, .cut⟩

/-- Whatever the fuel and the choices, the interpreter's answer is right.
No statement is left out, so `Stuck` misses no way of failing. -/
theorem interp_means (P : Program) : ∀ n ch ρ cs s,
    Outcome.Means P ρ cs s n (interp P n ch ρ cs s) := by
  intro n
  induction n using Nat.strongRecOn with
  | _ n ih =>
  intro ch ρ cs s
  cases n with
  | zero => rw [interp]; exact .cut
  | succ n =>
  have ihn := fun ch ρ cs s => ih n (Nat.lt_succ_self n) ch ρ cs s
  have ihl : ∀ left ch ρ cs s, left ≤ n →
      Outcome.Means P ρ cs s left (interp P (min left n) ch ρ cs s) := by
    intro left ch ρ cs s hl
    rw [Nat.min_eq_left hl]
    exact ih left (Nat.lt_succ_of_le hl) ch ρ cs s
  rw [interp]
  split
  · exact ⟨1, Nat.add_comm n 1, .fail⟩
  generalize ch.tail = ch
  cases s with
  | op o =>
    rw [proceed]
    split
    · rename_i he _
      exact ⟨1, Nat.add_comm n 1, .opEffect he⟩
    · exact ⟨1, Nat.add_comm n 1, .opNothing⟩
  | ret T a =>
    rw [proceed]
    cases hl : lookup ρ a with
    | some v => exact ⟨1, Nat.add_comm n 1, .ret hl⟩
    | none => exact .here (.retUnbound hl)
  | seq s₁ s₂ =>
    rw [proceed]
    exact (ihn ch ρ cs s₁).andThen (fun left ch hl => ihl left ch ρ cs s₂ hl) .seq .seqStop
      .seqLeft .seqRight
  | choice s₁ s₂ =>
    rw [proceed]
    split
    · exact (ihn _ ρ cs s₁).step .choiceLeft .choiceLeft
    · exact (ihn _ ρ cs s₂).step .choiceRight .choiceRight
  | loop body =>
    rw [proceed]
    split
    · exact (ihn _ ρ cs body).andThen (fun left ch hl => ihl left ch ρ cs (.loop body) hl)
        .loopStep .loopStop .loopBody .loopAgain
    · exact ⟨1, Nat.add_comm n 1, .loopDone⟩
  | letClosure x k ps r body rest =>
    rw [proceed]
    exact (ihn _ _ cs rest).step .letClosure .closureRest
  | letAlias x k y rest =>
    rw [proceed]
    cases hl : lookup ρ y with
    | some v => exact (ihn _ _ cs rest).step (.letAlias hl) (.aliasRest hl)
    | none => exact .here (.aliasUnbound hl)
  | callClosure x g args ts r rest =>
    rw [proceed]
    cases hl : lookup ρ g with
    | none => exact .here (.callUnbound hl)
    | some v =>
      cases v with
      | closure own ps r' body ρ' ks =>
        simp only
        split
        · rename_i hty
          obtain ⟨hts, hr⟩ := Bool.and_eq_true_iff.mp hty
          split
          · rename_i hconf
            have hconf := (argsConformB_iff _ _ _).mp hconf
            cases hb : bindArgs ρ ps args with
            | some ρa =>
              have hbind := (bindArgs_iff _ _ _ _).mp hb
              rw [Ty.ceiling_of_agree hr]
              exact (ihn _ _ _ body).bind (fun v left ch hl => ihl left ch _ cs rest hl)
                (fun h hv hc h' => .callClosure hl hts hr hconf hbind h hv hc (by rw [Ty.ceiling_of_agree hr]; exact h'))
                (.callClosureFails hl hts hr hconf hbind) (.callClosureCut hl hts hr hconf hbind)
                (.callBody hl hts hr hconf hbind) (.callReturns hl hts hr hconf hbind)
                (fun h hv hc h' => .callRest hl hts hr hconf hbind h hv hc (by rw [Ty.ceiling_of_agree hr]; exact h'))
            | none =>
              -- The types a call must pass are as many as the parameters.
              obtain ⟨ρa, hbind⟩ := bindArgs_some hconf
                (hconf.length.trans ((agrees_length hts).trans ps.types_length))
              rw [(bindArgs_iff _ _ _ _).mpr hbind] at hb
              cases hb
          · rename_i hconf
            exact .here (.callArgType hl fun h => hconf ((argsConformB_iff _ _ _).mpr h))
        · rename_i hty
          exact .here (.callType hl (Bool.eq_false_iff.mpr hty))
      | pool p => exact .here (.callNotClosure hl (fun _ _ _ _ _ _ h => by cases h))
      | base b => exact .here (.callNotClosure hl (fun _ _ _ _ _ _ h => by cases h))
      | ok v => exact .here (.callNotClosure hl (fun _ _ _ _ _ _ h => by cases h))
      | err v => exact .here (.callNotClosure hl (fun _ _ _ _ _ _ h => by cases h))
      | variant e tag b => exact .here (.callNotClosure hl (fun _ _ _ _ _ _ h => by cases h))
  | callFun x f args inst rest =>
    rw [proceed]
    cases hf : P.fns f with
    | none => exact .here (.funUnknown hf)
    | some d =>
      simp only
      split
      · rename_i hconf
        have hconf := (argsConformB_iff _ _ _).mp hconf
        cases hb : bindArgs ρ d.params args with
        | some ρf =>
          have hbind := (bindArgs_iff _ _ _ _).mp hb
          exact (ihn _ _ _ d.body).bind (fun v left ch hl => ihl left ch _ cs rest hl)
            (.callFun hf hconf hbind) (.callFunFails hf hconf hbind) (.callFunCut hf hconf hbind)
            (.funBody hf hconf hbind) (.funReturns hf hconf hbind) (.funRest hf hconf hbind)
        | none =>
          obtain ⟨ρf, hbind⟩ := bindArgs_some hconf (hconf.length.trans d.params.types_length)
          rw [(bindArgs_iff _ _ _ _).mpr hbind] at hb
          cases hb
      · rename_i hconf
        exact .here (.funArgType hf fun h => hconf ((argsConformB_iff _ _ _).mpr h))
  | letVal x ex rest =>
    rw [proceed]
    cases hv : ex.value P ρ (ch.headD false) with
    | some v => exact (ihn _ _ cs rest).step (.letVal (ex.value_evalV hv)) (.valRest (ex.value_evalV hv))
    | none => exact .here (.valNone (ex.value_none hv))
  | tryOk x ty y rest =>
    rw [proceed]
    cases hl : lookup ρ y with
    | none => exact .here (.tryUnbound hl)
    | some v =>
      cases v with
      | ok v =>
        simp only
        split
        · rename_i hc
          exact (ihn _ _ cs rest).step (.tryOk hl ((conformsB_iff _ _).mp hc)) (.tryRest hl)
        · rename_i hc
          exact .here (.tryType hl fun h => hc ((conformsB_iff _ _).mpr h))
      | err v => exact ⟨1, Nat.add_comm n 1, .tryErr hl⟩
      | closure own ps r body env ks =>
        exact .here (.tryNotResult hl (fun _ h => by cases h) (fun _ h => by cases h))
      | pool p => exact .here (.tryNotResult hl (fun _ h => by cases h) (fun _ h => by cases h))
      | base b => exact .here (.tryNotResult hl (fun _ h => by cases h) (fun _ h => by cases h))
      | variant e tag b =>
        exact .here (.tryNotResult hl (fun _ h => by cases h) (fun _ h => by cases h))
  | matchTag y tag z s₁ s₂ =>
    rw [proceed]
    cases hl : lookup ρ y with
    | none => exact .here (.matchUnbound hl)
    | some v =>
      simp only
      cases ht : v.tagOf with
      | none => exact .here (.matchNotTagged hl ht)
      | some tp =>
        obtain ⟨tag', pv⟩ := tp
        simp only
        split
        · rename_i heq
          subst heq
          exact (ihn _ _ cs s₁).step (.matchThen hl ht) (.matchThen hl ht)
        · rename_i hne
          exact (ihn _ _ cs s₂).step (.matchElse hl ht hne) (.matchElse hl ht hne)
  | noMatch y => rw [proceed]; exact .here .noMatch

/-! ## The same choices make the same run

`interp_means` finds a `Run` for each answer, but on its own would allow a
different one for each amount of fuel. With the choices fixed, more fuel
only carries the same run further. -/

/-- The events performed, whatever the answer. -/
def Outcome.events : Outcome → List Event
  | .ended t _ _ _ => t
  | .stuck t => t
  | .running t => t

/-- `r'` is what `k` more units of fuel make of `r`: a run that ended or got
stuck gives the same answer, with the extra fuel left over, and one still
running has performed the same events and perhaps more. -/
def Outcome.Extends (k : Nat) (r' : Outcome) : Outcome → Prop
  | .ended t e left ch => r' = .ended t e (left + k) ch
  | .stuck t => r' = .stuck t
  | .running t => ∃ t', r'.events = t ++ t'

theorem Outcome.events_after (t : List Event) (r : Outcome) : (r.after t).events = t ++ r.events := by
  cases r <;> rfl

theorem Outcome.events_andThen (r : Outcome) (next : Nat → List Bool → Outcome) :
    ∃ t, (r.andThen next).events = r.events ++ t := by
  cases r with
  | ended t e left ch =>
    cases e with
    | went => exact ⟨_, events_after _ _⟩
    | failed => exact ⟨[], (List.append_nil _).symm⟩
    | gave v => exact ⟨[], (List.append_nil _).symm⟩
  | stuck t => exact ⟨[], (List.append_nil _).symm⟩
  | running t => exact ⟨[], (List.append_nil _).symm⟩

theorem Outcome.events_bind (r : Outcome) (T : Ty) (next : Val → Nat → List Bool → Outcome) :
    ∃ t, (r.bind T next).events = r.events ++ t := by
  cases r with
  | ended t e left ch =>
    simp only [Outcome.bind]
    split
    · split
      · exact ⟨_, events_after _ _⟩
      · split <;> exact ⟨[], (List.append_nil _).symm⟩
    · exact ⟨[], (List.append_nil _).symm⟩
  | stuck t => exact ⟨[], (List.append_nil _).symm⟩
  | running t => exact ⟨[], (List.append_nil _).symm⟩

theorem Outcome.Extends.after {k r r'} (h : Outcome.Extends k r' r) (t : List Event) :
    Outcome.Extends k (r'.after t) (r.after t) := by
  cases r with
  | ended t₁ e left ch => cases h; rfl
  | stuck t₁ => cases h; rfl
  | running t₁ =>
    obtain ⟨t', h⟩ := h
    exact ⟨t', by rw [events_after, h, List.append_assoc]⟩

theorem Outcome.Extends.andThen {k r r' next next'} (h : Outcome.Extends k r' r)
    (hnext : ∀ left ch, Outcome.Extends k (next' (left + k) ch) (next left ch)) :
    Outcome.Extends k (r'.andThen next') (r.andThen next) := by
  cases r with
  | ended t e left ch =>
    cases h
    cases e with
    | went => exact (hnext left ch).after t
    | failed => rfl
    | gave v => rfl
  | stuck t => cases h; rfl
  | running t =>
    obtain ⟨t', h⟩ := h
    obtain ⟨u, hu⟩ := events_andThen r' next'
    exact ⟨t' ++ u, by rw [hu, h, List.append_assoc]⟩

theorem Outcome.Extends.bind {k r r' T next next'} (h : Outcome.Extends k r' r)
    (hnext : ∀ v left ch, Outcome.Extends k (next' v (left + k) ch) (next v left ch)) :
    Outcome.Extends k (r'.bind T next') (r.bind T next) := by
  cases r with
  | ended t e left ch =>
    cases h
    simp only [Outcome.bind]
    split
    · split
      · exact (hnext _ left ch).after t
      · by_cases hl : left = 0
        · simp only [hl, ite_true]
          split <;> exact ⟨[], (List.append_nil _).symm⟩
        · have hl' : ¬ left + k = 0 := by omega
          simp only [hl, hl', ite_false]
          rfl
    · rfl
  | stuck t => cases h; rfl
  | running t =>
    obtain ⟨t', h⟩ := h
    obtain ⟨u, hu⟩ := events_bind r' T next'
    exact ⟨t' ++ u, by rw [hu, h, List.append_assoc]⟩

/-- Given the same statement and the same choices, more fuel carries the
same run further: what it had performed stays performed, and once it has
ended or got stuck the answer does not change. So each list of choices is
one run, and the fuel is how far along it the interpreter goes. -/
theorem interp_more_fuel (P : Program) : ∀ n k ch ρ cs s,
    Outcome.Extends k (interp P (n + k) ch ρ cs s) (interp P n ch ρ cs s) := by
  intro n
  induction n using Nat.strongRecOn with
  | _ n ih =>
  intro k ch ρ cs s
  cases n with
  | zero => rw [interp.eq_def P 0]; exact ⟨_, rfl⟩
  | succ n =>
  have ihn := fun ch ρ cs s => ih n (Nat.lt_succ_self n) k ch ρ cs s
  have ihl : ∀ left ch ρ cs s, Outcome.Extends k (interp P (min (left + k) (n + k)) ch ρ cs s)
      (interp P (min left n) ch ρ cs s) := by
    intro left ch ρ cs s
    rw [show min (left + k) (n + k) = min left n + k by omega]
    exact ih _ (Nat.lt_succ_of_le (Nat.min_le_right _ _)) k ch ρ cs s
  rw [show n + 1 + k = n + k + 1 by omega]
  have same : ∀ t e ch, Outcome.Extends k (.ended t e (n + k) ch) (.ended t e n ch) :=
    fun _ _ _ => rfl
  have fail : ∀ t, Outcome.Extends k (.stuck t) (.stuck t) := fun _ => rfl
  rw [interp, interp]
  split
  · exact same _ _ _
  generalize ch.tail = ch
  cases s with
  | op o => rw [proceed, proceed]; split <;> exact same _ _ _
  | ret T a =>
    rw [proceed, proceed]
    split
    · exact same _ _ _
    · exact fail _
  | seq s₁ s₂ => rw [proceed, proceed]; exact (ihn _ _ _ _).andThen fun left ch => ihl left ch _ _ _
  | choice s₁ s₂ => rw [proceed, proceed]; split <;> exact ihn _ _ _ _
  | loop body =>
    rw [proceed, proceed]
    split
    · exact (ihn _ _ _ _).andThen fun left ch => ihl left ch _ _ _
    · exact same _ _ _
  | letClosure x c ps r body rest => rw [proceed, proceed]; exact ihn _ _ _ _
  | letAlias x c y rest =>
    rw [proceed, proceed]
    split
    · exact ihn _ _ _ _
    · exact fail _
  | callClosure x g args ts r rest =>
    rw [proceed, proceed]
    split
    · split
      · split
        · split
          · exact (ihn _ _ _ _).bind fun v left ch => ihl left ch _ _ _
          · exact fail _
        · exact fail _
      · exact fail _
    · exact fail _
  | callFun x f args inst rest =>
    rw [proceed, proceed]
    split
    · split
      · split
        · exact (ihn _ _ _ _).bind fun v left ch => ihl left ch _ _ _
        · exact fail _
      · exact fail _
    · exact fail _
  | letVal x ex rest =>
    rw [proceed, proceed]
    split
    · exact ihn _ _ _ _
    · exact fail _
  | tryOk x ty y rest =>
    rw [proceed, proceed]
    split
    · split
      · exact ihn _ _ _ _
      · exact fail _
    · exact same _ _ _
    · exact fail _
  | matchTag y tag z s₁ s₂ =>
    rw [proceed, proceed]
    split
    · split
      · split <;> exact ihn _ _ _ _
      · exact fail _
    · exact fail _
  | noMatch y => rw [proceed, proceed]; exact fail _

/-! ## Every run is reached -/

/-- The outcome of a run standing at `st` after the events `t`, with `left`
units of fuel and the choices `ch` unused. -/
def Status.outcome (t : List Event) (left : Nat) (ch : List Bool) : Status → Outcome
  | .ended e => .ended t e left ch
  | .cut => .running t

/-- For each run there are choices that make the interpreter take it, given
as much fuel as it begins statements, or more if it ended. -/
theorem Run.reached {P ρ cs s n t st} (h : Run P ρ cs s n t st) :
    ∃ ch, ∀ left ch', (st = .cut → left = 0) →
      interp P (n + left) (ch ++ ch') ρ cs s = st.outcome t left ch' := by
  have fuel1 : ∀ left, 1 + left = left + 1 := fun left => Nat.add_comm 1 left
  have fuelS : ∀ n left, n + 1 + left = (n + left) + 1 := by omega
  have fuel2 : ∀ n₁ n₂ left, n₁ + n₂ + 1 + left = (n₁ + (n₂ + left)) + 1 := by omega
  have fuelM : ∀ n₁ n₂ : Nat, min n₂ (n₁ + n₂) = n₂ := by omega
  have after : ∀ (st : Status) t₁ t₂ left ch',
      (st.outcome t₂ left ch').after t₁ = st.outcome (t₁ ++ t₂) left ch' := by
    intro st t₁ t₂ left ch'
    cases st <;> rfl
  have ended : ∀ t left ch' next,
      ((Status.ended .went).outcome t left ch').andThen next = (next left ch').after t :=
    fun _ _ _ _ => rfl
  have halted : ∀ {st : Status} {T t ch' next}, st.halts T →
      (st.outcome t 0 ch').bind T next = Status.cut.outcome t 0 ch' := by
    intro st T t ch' next hh
    cases st with
    | cut => rfl
    | ended e =>
      obtain ⟨v, hv, hc⟩ := hh
      have hc : conformsB T v = false := Bool.eq_false_iff.mpr fun h => hc ((conformsB_iff _ _).mp h)
      simp only [Status.outcome, Outcome.bind, hv, hc, Bool.false_eq_true, ite_false, ite_true]
  have stopped : ∀ {st : Status} {t left ch' next}, st ≠ .ended .went →
      (st.outcome t left ch').andThen next = st.outcome t left ch' := by
    intro st t left ch' next hne
    cases st with
    | cut => rfl
    | ended e =>
      cases e with
      | went => exact absurd rfl hne
      | failed => rfl
      | gave v => rfl
  induction h with
  | cut =>
    refine ⟨[], fun left ch' hl => ?_⟩
    rw [hl rfl, interp]
    rfl
  | opEffect he =>
    refine ⟨[false, false], fun left ch' _ => ?_⟩
    rw [fuel1, List.cons_append, interp_proceeds, proceed, he]
    rfl
  | @opNothing _ _ o =>
    refine ⟨[false, true], fun left ch' _ => ?_⟩
    rw [fuel1, List.cons_append, interp_proceeds, proceed]
    cases o.effect <;> rfl
  | fail =>
    refine ⟨[true], fun left ch' _ => ?_⟩
    rw [fuel1, List.cons_append, interp_fails]
    rfl
  | ret hy =>
    refine ⟨[false], fun left ch' _ => ?_⟩
    rw [fuel1, List.cons_append, interp_proceeds, proceed, hy]
    rfl
  | seq _ _ ih₁ ih₂ =>
    obtain ⟨ch₁, h₁⟩ := ih₁
    obtain ⟨ch₂, h₂⟩ := ih₂
    refine ⟨false :: (ch₁ ++ ch₂), fun left ch' hl => ?_⟩
    rw [fuel2, List.cons_append, List.append_assoc, interp_proceeds, proceed, h₁ _ _ (fun h => by cases h), ended, fuelM,
      h₂ _ _ hl, after]
  | seqStop _ hne ih =>
    obtain ⟨ch, h⟩ := ih
    refine ⟨false :: ch, fun left ch' hl => ?_⟩
    rw [fuelS, List.cons_append, interp_proceeds, proceed, h _ _ hl, stopped hne]
  | choiceLeft _ ih =>
    obtain ⟨ch, h⟩ := ih
    refine ⟨false :: true :: ch, fun left ch' hl => ?_⟩
    rw [fuelS, List.cons_append, interp_proceeds, proceed]
    exact h _ _ hl
  | choiceRight _ ih =>
    obtain ⟨ch, h⟩ := ih
    refine ⟨false :: false :: ch, fun left ch' hl => ?_⟩
    rw [fuelS, List.cons_append, interp_proceeds, proceed]
    exact h _ _ hl
  | letClosure _ ih =>
    obtain ⟨ch, h⟩ := ih
    refine ⟨false :: ch, fun left ch' hl => ?_⟩
    rw [fuelS, List.cons_append, interp_proceeds, proceed, h _ _ hl]
  | letAlias hy _ ih =>
    obtain ⟨ch, h⟩ := ih
    refine ⟨false :: ch, fun left ch' hl => ?_⟩
    rw [fuelS, List.cons_append, interp_proceeds, proceed, hy]
    exact h _ _ hl
  | callClosure hx hts hr hconf hbind _ hv hc _ ih₁ ih₂ =>
    obtain ⟨ch₁, h₁⟩ := ih₁
    obtain ⟨ch₂, h₂⟩ := ih₂
    refine ⟨false :: (ch₁ ++ ch₂), fun left ch' hl => ?_⟩
    rw [fuel2, List.cons_append, List.append_assoc, interp_proceeds, proceed, hx]
    simp only [hts, hr, Bool.and_self, (argsConformB_iff _ _ _).mpr hconf, (bindArgs_iff _ _ _ _).mpr hbind, ite_true]
    rw [h₁ _ _ (fun h => by cases h)]
    simp only [Status.outcome, Outcome.bind, hv, (conformsB_iff _ _).mpr hc, ite_true]
    rw [fuelM, h₂ _ _ hl, after]
    cases ‹Status› <;> rfl
  | callClosureFails hx hts hr hconf hbind _ hv ih =>
    obtain ⟨ch, h⟩ := ih
    refine ⟨false :: ch, fun left ch' hl => ?_⟩
    rw [fuelS, List.cons_append, interp_proceeds, proceed, hx]
    simp only [hts, hr, Bool.and_self, (argsConformB_iff _ _ _).mpr hconf, (bindArgs_iff _ _ _ _).mpr hbind, ite_true]
    rw [h _ _ (fun h => by cases h)]
    simp only [Status.outcome, Outcome.bind, hv]
  | callClosureCut hx hts hr hconf hbind _ hh ih =>
    obtain ⟨ch, h⟩ := ih
    refine ⟨false :: ch, fun left ch' hl => ?_⟩
    rw [hl rfl, fuelS, List.cons_append, interp_proceeds, proceed, hx]
    simp only [hts, hr, Bool.and_self, (argsConformB_iff _ _ _).mpr hconf, (bindArgs_iff _ _ _ _).mpr hbind, ite_true]
    have h := h 0 ch' (fun _ => rfl)
    rw [Nat.add_zero] at h
    rw [h]
    exact halted hh
  | callFun hf hconf hbind _ hv hc _ ih₁ ih₂ =>
    obtain ⟨ch₁, h₁⟩ := ih₁
    obtain ⟨ch₂, h₂⟩ := ih₂
    refine ⟨false :: (ch₁ ++ ch₂), fun left ch' hl => ?_⟩
    rw [fuel2, List.cons_append, List.append_assoc, interp_proceeds, proceed, hf]
    simp only [(argsConformB_iff _ _ _).mpr hconf, (bindArgs_iff _ _ _ _).mpr hbind, ite_true]
    rw [h₁ _ _ (fun h => by cases h)]
    simp only [Status.outcome, Outcome.bind, hv, (conformsB_iff _ _).mpr hc, ite_true]
    rw [fuelM, h₂ _ _ hl, after]
    cases ‹Status› <;> rfl
  | callFunFails hf hconf hbind _ hv ih =>
    obtain ⟨ch, h⟩ := ih
    refine ⟨false :: ch, fun left ch' hl => ?_⟩
    rw [fuelS, List.cons_append, interp_proceeds, proceed, hf]
    simp only [(argsConformB_iff _ _ _).mpr hconf, (bindArgs_iff _ _ _ _).mpr hbind, ite_true]
    rw [h _ _ (fun h => by cases h)]
    simp only [Status.outcome, Outcome.bind, hv]
  | callFunCut hf hconf hbind _ hh ih =>
    obtain ⟨ch, h⟩ := ih
    refine ⟨false :: ch, fun left ch' hl => ?_⟩
    rw [hl rfl, fuelS, List.cons_append, interp_proceeds, proceed, hf]
    simp only [(argsConformB_iff _ _ _).mpr hconf, (bindArgs_iff _ _ _ _).mpr hbind, ite_true]
    have h := h 0 ch' (fun _ => rfl)
    rw [Nat.add_zero] at h
    rw [h]
    exact halted hh
  | loopDone =>
    refine ⟨[false, false], fun left ch' _ => ?_⟩
    rw [fuel1, List.cons_append, interp_proceeds, proceed]
    rfl
  | loopStep _ _ ih₁ ih₂ =>
    obtain ⟨ch₁, h₁⟩ := ih₁
    obtain ⟨ch₂, h₂⟩ := ih₂
    refine ⟨false :: true :: (ch₁ ++ ch₂), fun left ch' hl => ?_⟩
    rw [fuel2, List.cons_append, interp_proceeds, proceed]
    simp only [List.cons_append, List.headD_cons, List.tail_cons, ite_true]
    rw [List.append_assoc, h₁ _ _ (fun h => by cases h), ended, fuelM,
      h₂ _ _ hl, after]
  | loopStop _ hne ih =>
    obtain ⟨ch, h⟩ := ih
    refine ⟨false :: true :: ch, fun left ch' hl => ?_⟩
    rw [fuelS, List.cons_append, interp_proceeds, proceed]
    simp only [List.cons_append, List.headD_cons, List.tail_cons, ite_true]
    rw [h _ _ hl, stopped hne]
  | letVal hv _ ih =>
    obtain ⟨ch, h⟩ := ih
    obtain ⟨worked, hw⟩ := hv.value
    refine ⟨false :: worked :: ch, fun left ch' hl => ?_⟩
    rw [fuelS, List.cons_append, interp_proceeds, proceed]
    simp only [List.cons_append, List.headD_cons, List.tail_cons, hw]
    exact h _ _ hl
  | tryOk hy hc _ ih =>
    obtain ⟨ch, h⟩ := ih
    refine ⟨false :: ch, fun left ch' hl => ?_⟩
    rw [fuelS, List.cons_append, interp_proceeds, proceed, hy]
    simp only [(conformsB_iff _ _).mpr hc, ite_true]
    exact h _ _ hl
  | tryErr hy =>
    refine ⟨[false], fun left ch' _ => ?_⟩
    rw [fuel1, List.cons_append, interp_proceeds, proceed, hy]
    rfl
  | matchThen hy ht _ ih =>
    obtain ⟨ch, h⟩ := ih
    refine ⟨false :: ch, fun left ch' hl => ?_⟩
    rw [fuelS, List.cons_append, interp_proceeds, proceed, hy]
    simp only [ht, ite_true]
    exact h _ _ hl
  | matchElse hy ht hne _ ih =>
    obtain ⟨ch, h⟩ := ih
    refine ⟨false :: ch, fun left ch' hl => ?_⟩
    rw [fuelS, List.cons_append, interp_proceeds, proceed, hy]
    simp only [ht, hne, ite_false]
    exact h _ _ hl

/-- What a statement does does not depend on the ceilings it runs under;
only the events' record of them does. -/
theorem Eval.under {P ρ cs s t e} (h : Eval P ρ cs s t e) : ∀ cs', ∃ t', Eval P ρ cs' s t' e := by
  induction h with
  | opEffect he => intro cs'; exact ⟨_, .opEffect he⟩
  | opNothing => intro cs'; exact ⟨_, .opNothing⟩
  | fail => intro cs'; exact ⟨_, .fail⟩
  | ret hl => intro cs'; exact ⟨_, .ret hl⟩
  | seq _ _ ih₁ ih₂ =>
    intro cs'
    obtain ⟨_, h₁⟩ := ih₁ cs'
    obtain ⟨_, h₂⟩ := ih₂ cs'
    exact ⟨_, .seq h₁ h₂⟩
  | seqStop _ hne ih => intro cs'; obtain ⟨_, h⟩ := ih cs'; exact ⟨_, .seqStop h hne⟩
  | choiceLeft _ ih => intro cs'; obtain ⟨_, h⟩ := ih cs'; exact ⟨_, .choiceLeft h⟩
  | choiceRight _ ih => intro cs'; obtain ⟨_, h⟩ := ih cs'; exact ⟨_, .choiceRight h⟩
  | letClosure _ ih => intro cs'; obtain ⟨_, h⟩ := ih cs'; exact ⟨_, .letClosure h⟩
  | letAlias hl _ ih => intro cs'; obtain ⟨_, h⟩ := ih cs'; exact ⟨_, .letAlias hl h⟩
  | @callClosure _ _ _ _ _ _ _ _ _ _ _ _ _ ks _ _ _ _ _ _ hl hts hr hconf hbind _ hv hc _ ih₁ ih₂ =>
    intro cs'
    obtain ⟨_, h₁⟩ := ih₁ (ks ++ cs')
    obtain ⟨_, h₂⟩ := ih₂ cs'
    exact ⟨_, .callClosure hl hts hr hconf hbind h₁ hv hc h₂⟩
  | @callClosureFails _ _ _ _ _ _ _ _ _ _ _ _ _ ks _ _ _ hl hts hr hconf hbind _ hv ih =>
    intro cs'
    obtain ⟨_, h⟩ := ih (ks ++ cs')
    exact ⟨_, .callClosureFails hl hts hr hconf hbind h hv⟩
  | callFun hf hconf hbind _ hv hc _ ih₁ ih₂ =>
    intro cs'
    obtain ⟨_, h₁⟩ := ih₁ cs'
    obtain ⟨_, h₂⟩ := ih₂ cs'
    exact ⟨_, .callFun hf hconf hbind h₁ hv hc h₂⟩
  | callFunFails hf hconf hbind _ hv ih =>
    intro cs'
    obtain ⟨_, h⟩ := ih cs'
    exact ⟨_, .callFunFails hf hconf hbind h hv⟩
  | loopDone => intro cs'; exact ⟨_, .loopDone⟩
  | loopStep _ _ ih₁ ih₂ =>
    intro cs'
    obtain ⟨_, h₁⟩ := ih₁ cs'
    obtain ⟨_, h₂⟩ := ih₂ cs'
    exact ⟨_, .loopStep h₁ h₂⟩
  | loopStop _ hne ih => intro cs'; obtain ⟨_, h⟩ := ih cs'; exact ⟨_, .loopStop h hne⟩
  | letVal hv _ ih => intro cs'; obtain ⟨_, h⟩ := ih cs'; exact ⟨_, .letVal hv h⟩
  | tryOk hl hc _ ih => intro cs'; obtain ⟨_, h⟩ := ih cs'; exact ⟨_, .tryOk hl hc h⟩
  | tryErr hl => intro cs'; exact ⟨_, .tryErr hl⟩
  | matchThen hl ht _ ih => intro cs'; obtain ⟨_, h⟩ := ih cs'; exact ⟨_, .matchThen hl ht h⟩
  | matchElse hl ht hne _ ih =>
    intro cs'
    obtain ⟨_, h⟩ := ih cs'
    exact ⟨_, .matchElse hl ht hne h⟩

/-- For each way of failing on the list there are choices that make the
interpreter fail. -/
theorem Stuck.reached {P ρ s} (h : Stuck P ρ s) : ∀ cs, ∃ n ch t, interp P n ch ρ cs s = .stuck t := by
  have next : ∀ {ρ cs s₁ s₂ t}, Eval P ρ cs s₁ t .went →
      (∀ cs, ∃ n ch t, interp P n ch ρ cs s₂ = .stuck t) → ∀ cs, ∃ n ch t,
        ((interp P n ch ρ cs s₁).andThen fun left ch =>
          interp P (min left n) ch ρ cs s₂) = .stuck t := by
    intro ρ cs₀ s₁ s₂ t h₁ h₂ cs
    obtain ⟨t₁, h₁⟩ := h₁.under cs
    obtain ⟨n₁, h₁⟩ := h₁.run
    obtain ⟨ch₁, h₁⟩ := h₁.reached
    obtain ⟨n₂, ch₂, t₂, h₂⟩ := h₂ cs
    refine ⟨n₁ + n₂, ch₁ ++ ch₂, t₁ ++ t₂, ?_⟩
    rw [h₁ _ _ (fun h => by cases h)]
    simp only [Status.outcome, Outcome.andThen]
    rw [show min n₂ (n₁ + n₂) = n₂ by omega, h₂]
    rfl
  -- A body that gives back what is not of the type it returns.
  have odd : ∀ {ρ cs body t e v} {T : Ty}, Eval P ρ cs body t e → e.value T = some v → ¬ Conforms T v →
      ∀ cs', ∃ n ch t', ∀ next, (interp P n ch ρ cs' body).bind T next = .stuck t' := by
    intro ρ cs body t e v T hbody hv hnc cs'
    obtain ⟨t₁, h₁⟩ := hbody.under cs'
    obtain ⟨n₁, h₁⟩ := h₁.run
    obtain ⟨ch₁, h₁⟩ := h₁.reached
    have hc : conformsB T v = false := Bool.eq_false_iff.mpr fun h => hnc ((conformsB_iff _ _).mp h)
    refine ⟨n₁ + 1, ch₁ ++ [], t₁, fun next => ?_⟩
    rw [h₁ _ _ (fun h => by cases h)]
    simp only [Status.outcome, Outcome.bind, hv, hc, Bool.false_eq_true, ite_false, Nat.one_ne_zero]
  -- What follows a call fails.
  have onward : ∀ {ρ₁ cs₁ body t e v ρ₂ rest} {T : Ty}, Eval P ρ₁ cs₁ body t e → e.value T = some v → Conforms T v →
      (∀ cs, ∃ n ch t, interp P n ch ρ₂ cs rest = .stuck t) → ∀ cs' cs, ∃ n ch t', ∀ env : Val → Env, env v = ρ₂ →
        ((interp P n ch ρ₁ cs' body).bind T fun v left ch => interp P (min left n) ch (env v) cs rest) = .stuck t' := by
    intro ρ₁ cs₁ body t e v ρ₂ rest T hbody hv hc h₂ cs' cs
    obtain ⟨t₁, h₁⟩ := hbody.under cs'
    obtain ⟨n₁, h₁⟩ := h₁.run
    obtain ⟨ch₁, h₁⟩ := h₁.reached
    obtain ⟨n₂, ch₂, t₂, h₂⟩ := h₂ cs
    refine ⟨n₁ + n₂, ch₁ ++ ch₂, t₁ ++ t₂, fun env henv => ?_⟩
    rw [h₁ _ _ (fun h => by cases h)]
    simp only [Status.outcome, Outcome.bind, hv, (conformsB_iff _ _).mpr hc, ite_true, henv]
    rw [show min n₂ (n₁ + n₂) = n₂ by omega, h₂]
    rfl
  induction h with
  | callUnbound hl => intro cs; refine ⟨1, [false], [], ?_⟩; rw [interp_proceeds, proceed, hl]
  | @callNotClosure _ _ _ _ _ _ _ v hl hnc =>
    intro cs
    refine ⟨1, [false], [], ?_⟩
    rw [interp_proceeds, proceed, hl]
    cases v with
    | closure own ps r' body ρ' ks => exact absurd rfl (hnc own ps r' body ρ' ks)
    | _ => rfl
  | callType hl hne =>
    intro cs
    refine ⟨1, [false], [], ?_⟩
    rw [interp_proceeds, proceed, hl]
    simp only [hne, Bool.false_eq_true, ite_false]
  | callArgType hl hnc =>
    intro cs
    refine ⟨1, [false], [], ?_⟩
    rw [interp_proceeds, proceed, hl]
    simp only
    split
    · split
      · rename_i hc
        exact absurd ((argsConformB_iff _ _ _).mp hc) hnc
      · rfl
    · rfl
  | @callBody _ _ _ _ _ _ _ _ _ _ _ _ ks _ hl hts hr hconf hbind _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := ih (ks ++ cs)
    refine ⟨n + 1, false :: ch, t, ?_⟩
    rw [interp_proceeds, proceed, hl]
    simp only [hts, hr, Bool.and_self, (argsConformB_iff _ _ _).mpr hconf, (bindArgs_iff _ _ _ _).mpr hbind, ite_true, h]
    rfl
  | callReturns hl hts hr hconf hbind hbody hv hnc =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := odd hbody hv hnc (_ ++ cs)
    refine ⟨n + 1, false :: ch, t, ?_⟩
    rw [interp_proceeds, proceed, hl]
    simp only [hts, hr, Bool.and_self, (argsConformB_iff _ _ _).mpr hconf, (bindArgs_iff _ _ _ _).mpr hbind, ite_true]
    exact h _
  | callRest hl hts hr hconf hbind hbody hv hc _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := onward hbody hv hc ih (_ ++ cs) cs
    refine ⟨n + 1, false :: ch, t, ?_⟩
    rw [interp_proceeds, proceed, hl]
    simp only [hts, hr, Bool.and_self, (argsConformB_iff _ _ _).mpr hconf, (bindArgs_iff _ _ _ _).mpr hbind, ite_true]
    exact h (fun v => (_, v.underCeiling _) :: _) rfl
  | funUnknown hf => intro cs; refine ⟨1, [false], [], ?_⟩; rw [interp_proceeds, proceed, hf]
  | funArgType hf hnc =>
    intro cs
    refine ⟨1, [false], [], ?_⟩
    rw [interp_proceeds, proceed, hf]
    simp only
    split
    · rename_i hc
      exact absurd ((argsConformB_iff _ _ _).mp hc) hnc
    · rfl
  | funBody hf hconf hbind _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := ih cs
    refine ⟨n + 1, false :: ch, t, ?_⟩
    rw [interp_proceeds, proceed, hf]
    simp only [(argsConformB_iff _ _ _).mpr hconf, (bindArgs_iff _ _ _ _).mpr hbind, ite_true, h]
    rfl
  | funReturns hf hconf hbind hbody hv hnc =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := odd hbody hv hnc cs
    refine ⟨n + 1, false :: ch, t, ?_⟩
    rw [interp_proceeds, proceed, hf]
    simp only [(argsConformB_iff _ _ _).mpr hconf, (bindArgs_iff _ _ _ _).mpr hbind, ite_true]
    exact h _
  | funRest hf hconf hbind hbody hv hc _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := onward hbody hv hc ih cs cs
    refine ⟨n + 1, false :: ch, t, ?_⟩
    rw [interp_proceeds, proceed, hf]
    simp only [(argsConformB_iff _ _ _).mpr hconf, (bindArgs_iff _ _ _ _).mpr hbind, ite_true]
    exact h (fun v => (_, v.underCeiling _) :: _) rfl
  | retUnbound hl => intro cs; refine ⟨1, [false], [], ?_⟩; rw [interp_proceeds, proceed, hl]
  | aliasUnbound hl => intro cs; refine ⟨1, [false], [], ?_⟩; rw [interp_proceeds, proceed, hl]
  | aliasRest hl _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := ih cs
    refine ⟨n + 1, false :: ch, t, ?_⟩
    rw [interp_proceeds, proceed, hl]
    exact h
  | closureRest _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := ih cs
    refine ⟨n + 1, false :: ch, t, ?_⟩
    rw [interp_proceeds, proceed, h]
  | @valNone _ _ ex _ hno =>
    intro cs
    refine ⟨1, [false], [], ?_⟩
    rw [interp_proceeds, proceed]
    split
    · rename_i hv
      exact absurd (ex.value_evalV hv) (hno _)
    · rfl
  | valRest hv _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := ih cs
    obtain ⟨worked, hw⟩ := hv.value
    refine ⟨n + 1, false :: worked :: ch, t, ?_⟩
    rw [interp_proceeds, proceed]
    simp only [List.headD_cons, List.tail_cons, hw]
    exact h
  | tryUnbound hl => intro cs; refine ⟨1, [false], [], ?_⟩; rw [interp_proceeds, proceed, hl]
  | @tryNotResult _ _ _ _ _ v hl hok herr =>
    intro cs
    refine ⟨1, [false], [], ?_⟩
    rw [interp_proceeds, proceed, hl]
    cases v with
    | ok w => exact absurd rfl (hok w)
    | err w => exact absurd rfl (herr w)
    | _ => rfl
  | @tryType _ _ ty _ _ v hl hnc =>
    intro cs
    refine ⟨1, [false], [], ?_⟩
    rw [interp_proceeds, proceed, hl]
    simp only
    split
    · rename_i hc
      exact absurd ((conformsB_iff _ _).mp hc) hnc
    · rfl
  | @tryRest _ _ ty _ _ v hl _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := ih cs
    by_cases hc : conformsB ty v = true
    · refine ⟨n + 1, false :: ch, t, ?_⟩
      rw [interp_proceeds, proceed, hl]
      simp only [hc, ite_true]
      exact h
    · refine ⟨1, [false], [], ?_⟩
      rw [interp_proceeds, proceed, hl]
      simp only [hc, Bool.false_eq_true, ite_false]
  | matchUnbound hl => intro cs; refine ⟨1, [false], [], ?_⟩; rw [interp_proceeds, proceed, hl]
  | matchNotTagged hl ht =>
    intro cs
    refine ⟨1, [false], [], ?_⟩
    rw [interp_proceeds, proceed, hl]
    simp only [ht]
  | matchThen hl ht _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := ih cs
    refine ⟨n + 1, false :: ch, t, ?_⟩
    rw [interp_proceeds, proceed, hl]
    simp only [ht, ite_true]
    exact h
  | matchElse hl ht hne _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := ih cs
    refine ⟨n + 1, false :: ch, t, ?_⟩
    rw [interp_proceeds, proceed, hl]
    simp only [ht, hne, ite_false]
    exact h
  | noMatch => intro cs; refine ⟨1, [false], [], ?_⟩; rw [interp_proceeds, proceed]
  | seqLeft _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := ih cs
    refine ⟨n + 1, false :: ch, t, ?_⟩
    rw [interp_proceeds, proceed, h]
    rfl
  | seqRight h₁ _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := next h₁ ih cs
    refine ⟨n + 1, false :: ch, t, ?_⟩
    rw [interp_proceeds, proceed]
    exact h
  | choiceLeft _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := ih cs
    refine ⟨n + 1, false :: true :: ch, t, ?_⟩
    rw [interp_proceeds, proceed]
    exact h
  | choiceRight _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := ih cs
    refine ⟨n + 1, false :: false :: ch, t, ?_⟩
    rw [interp_proceeds, proceed]
    exact h
  | loopBody _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := ih cs
    refine ⟨n + 1, false :: true :: ch, t, ?_⟩
    rw [interp_proceeds, proceed]
    simp only [List.headD_cons, List.tail_cons, ite_true, h]
    rfl
  | loopAgain h₁ _ ih =>
    intro cs
    obtain ⟨n, ch, t, h⟩ := next h₁ ih cs
    refine ⟨n + 1, false :: true :: ch, t, ?_⟩
    rw [interp_proceeds, proceed]
    simp only [List.headD_cons, List.tail_cons, ite_true]
    exact h

/-! ## The interpreter and the relations agree -/

/-- The runs the interpreter ends are exactly the `Eval`s. -/
theorem interp_ended_iff {P ρ cs s t e} :
    (∃ n ch left ch', interp P n ch ρ cs s = .ended t e left ch') ↔ Eval P ρ cs s t e := by
  refine ⟨fun ⟨n, ch, left, ch', h⟩ => ?_, fun h => ?_⟩
  · have hm := interp_means P n ch ρ cs s
    rw [h] at hm
    obtain ⟨_, _, hr⟩ := hm
    exact hr.eval_of e rfl
  · obtain ⟨n, hr⟩ := h.run
    obtain ⟨ch, hi⟩ := hr.reached
    exact ⟨_, _, 0, [], hi 0 [] (fun _ => rfl)⟩

/-- The runs it is still in after `n` statements are exactly the runs cut
there. -/
theorem interp_running_iff {P ρ cs s n t} :
    (∃ ch, interp P n ch ρ cs s = .running t) ↔ Run P ρ cs s n t .cut := by
  refine ⟨fun ⟨ch, h⟩ => ?_, fun h => ?_⟩
  · have hm := interp_means P n ch ρ cs s
    rw [h] at hm
    exact hm
  · obtain ⟨ch, hi⟩ := h.reached
    exact ⟨_, hi 0 [] (fun _ => rfl)⟩

/-- It fails exactly where `Stuck` says a run can: the list neither misses
a way of failing nor has one that cannot happen. -/
theorem interp_stuck_iff {P ρ cs s} : (∃ n ch t, interp P n ch ρ cs s = .stuck t) ↔ Stuck P ρ s := by
  refine ⟨fun ⟨n, ch, t, h⟩ => ?_, fun h => h.reached cs⟩
  have hm := interp_means P n ch ρ cs s
  rw [h] at hm
  exact hm.1

/-- A whole shaped program, run from nothing with any choices, whatever fails
in it, has after any number of statements either ended or gone on: it is
never stuck. -/
theorem program_progress {P T s} (hP : ShapeOk P) (hs : Shaped P T [] s) (n : Nat) (ch : List Bool) :
    (∃ t e left ch', interp P n ch [] [] s = .ended t e left ch' ∧ Eval P [] [] s t e) ∨
    (∃ t, interp P n ch [] [] s = .running t ∧ Run P [] [] s n t .cut) := by
  have hm := interp_means P n ch [] [] s
  cases h : interp P n ch [] [] s with
  | ended t e left ch' =>
    rw [h] at hm
    obtain ⟨_, _, hr⟩ := hm
    exact Or.inl ⟨t, e, left, ch', rfl, hr.eval_of e rfl⟩
  | stuck t => rw [h] at hm; exact absurd hm.1 (program_shapes_sound hP hs)
  | running t => rw [h] at hm; exact Or.inr ⟨t, rfl, hm⟩

end NucleScript
