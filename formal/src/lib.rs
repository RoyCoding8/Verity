#[cfg(kani)]
pub(crate) fn pick<T: Copy>(choices: &[T]) -> T {
    let idx: usize = kani::any();
    kani::assume(idx < choices.len());
    choices[idx]
}

#[cfg(kani)]
mod check_policy_laws;
#[cfg(kani)]
mod desktop_core_laws;
#[cfg(kani)]
mod json_laws;
#[cfg(kani)]
mod provider_laws;
#[cfg(kani)]
mod runtime_core_laws;
#[cfg(kani)]
mod types_laws;
#[cfg(kani)]
mod verdict_gate;
