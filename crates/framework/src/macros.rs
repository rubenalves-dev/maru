#[macro_export]
macro_rules! source {
    () => {
        $crate::Source::Default
    };
    (path) => {
        $crate::Source::Path
    };
    (query) => {
        $crate::Source::Query
    };
}
