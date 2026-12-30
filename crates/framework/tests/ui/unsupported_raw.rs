use framework::operation_input;

#[operation_input]
struct RawInput {
    #[http(raw)]
    bytes: String,
}

fn main() {}
