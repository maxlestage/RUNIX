import Testing

@testable import Basket

@Test func anEmptyBasketCostsNothing() {
    #expect(Basket().total == 0)
}

@Test func whatIsTakenTwiceIsPaidTwice() throws {
    var basket = Basket()
    try basket.add("tea", price: 450)
    try basket.add("cup", price: 700, count: 2)
    #expect(basket.total == 1850)
}

@Test func nothingIsNoLine() {
    var basket = Basket()
    #expect(throws: Basket.Refused.nothing("tea")) {
        try basket.add("tea", price: 450, count: 0)
    }
    #expect(basket.lines.isEmpty)
}
