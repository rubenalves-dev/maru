use framework::operation_input;

#[operation_input]
struct MultipleSources {
    #[http(body, query)]
    id: u64,
}

fn main() {}
