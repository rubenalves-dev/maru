use framework::operation_input;

#[operation_input]
struct AliasOnPath {
    #[http(path)]
    #[serde(alias = "projectId")]
    project_id: u64,
}

fn main() {}
