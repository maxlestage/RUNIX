/// What a customer takes, in cents: no rounding error.
public struct Basket: Sendable {
    public struct Line: Equatable, Sendable {
        public let name: String
        public let price: Int
        public let count: Int
    }

    public enum Refused: Error, Equatable {
        case nothing(String)
    }

    public private(set) var lines: [Line] = []

    public init() {}

    public var total: Int {
        lines.reduce(0) { $0 + $1.price * $1.count }
    }

    public mutating func add(_ name: String, price: Int, count: Int = 1) throws(Refused) {
        guard count > 0 else { throw .nothing(name) }
        lines.append(Line(name: name, price: price, count: count))
    }
}
