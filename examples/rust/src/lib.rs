/// What is said to `name`, or to everyone.
pub fn greeting(name: Option<&str>) -> String {
    format!("Hello, {}!", name.unwrap_or("world"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn someone_is_greeted_by_name() {
        assert_eq!(greeting(Some("Ada")), "Hello, Ada!");
    }

    #[test]
    fn everyone_is_greeted_without_one() {
        assert_eq!(greeting(None), "Hello, world!");
    }
}
