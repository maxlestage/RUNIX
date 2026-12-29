"""What a basket costs, in cents."""


def total(prices: list[int], discount: int = 0) -> int:
    """The sum of the prices, less a discount in percent, rounded down."""
    if not 0 <= discount <= 100:
        raise ValueError(f"a discount of {discount} %")
    return sum(prices) * (100 - discount) // 100
