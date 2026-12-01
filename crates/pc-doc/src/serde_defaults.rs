//! Serde field defaults, and the predicates that leave a field out of the file at its default.

pub(crate) fn one<T: From<u8>>() -> T {
    T::from(1)
}
pub(crate) fn is_zero<T: From<u8> + PartialEq>(v: &T) -> bool {
    *v == T::from(0)
}
pub(crate) fn is_one<T: From<u8> + PartialEq>(v: &T) -> bool {
    *v == T::from(1)
}
pub(crate) fn is_true(v: &bool) -> bool {
    *v
}
pub(crate) fn is_false(v: &bool) -> bool {
    !*v
}
