fn main() {
    println!("{}", greet::greeting(std::env::args().nth(1).as_deref()));
}
