use framework::{PageParams, operation_input};

#[operation_input]
struct FlattenWithRename {
    #[serde(flatten, rename = "page")]
    page: PageParams,
}

fn main() {}
