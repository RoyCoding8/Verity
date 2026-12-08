#[cfg(kani)]
pub(crate) fn pick<T: Copy>(choices: &[T]) -> T {
    let idx: usize = kani::any();
    kani::assume(idx < choices.len());
    choices[idx]
}

