/// The sum of the prices of the products; none when one of them is not sold.
pub fn total(products: &[&str]) -> Option<u32> {
    products.iter().map(|p| prices::price(p)).sum()
}

#[test]
fn a_basket_costs_what_is_in_it() {
    assert_eq!(total(&["pencil", "eraser"]), Some(449));
    assert_eq!(total(&["pencil", "moon"]), None);
}
