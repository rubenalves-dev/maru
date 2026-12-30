use framework::operation_input;

#[operation_input]
struct DuplicateWireName {
    #[serde(rename = "id")]
    project_id: u64,
    #[serde(alias = "id")]
    issue_id: u64,
}

fn main() {}
