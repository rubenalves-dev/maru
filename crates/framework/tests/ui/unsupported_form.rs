use framework::operation_input;

#[operation_input]
struct FormInput {
    #[http(form)]
    name: String,
}

fn main() {}
