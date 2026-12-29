/// What a product costs, in cents; none when it is not sold.
pub fn price(product: &str) -> Option<u32> {
    match product {
        "pencil" => Some(250),
        "eraser" => Some(199),
        _ => None,
    }
}

#[test]
fn a_product_that_is_not_sold_has_no_price() {
    assert_eq!(price("pencil"), Some(250));
    assert_eq!(price("moon"), None);
}
