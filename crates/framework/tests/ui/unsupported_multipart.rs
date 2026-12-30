use framework::operation_input;

#[operation_input]
struct MultipartInput {
    #[http(multipart)]
    file: String,
}

fn main() {}
