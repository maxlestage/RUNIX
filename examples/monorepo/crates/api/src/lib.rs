/// The answer to `GET /total?products=…`: its status and its body.
pub fn answer(products: &str) -> (u16, String) {
    let products: Vec<&str> = products.split(',').collect();
    match basket::total(&products) {
        Some(cents) => (200, format!("{{\"cents\":{cents}}}")),
        None => (404, "{\"error\":\"not sold\"}".to_owned()),
    }
}

#[test]
fn a_total_is_told() {
    assert_eq!(answer("pencil,eraser"), (200, "{\"cents\":449}".to_owned()));
    assert_eq!(answer("moon").0, 404);
}
