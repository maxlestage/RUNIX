import pytest

from basket import total


def test_the_prices_are_added():
    assert total([250, 199]) == 449


def test_a_discount_is_taken_off():
    assert total([250, 199], discount=10) == 404


def test_a_discount_is_a_percentage():
    with pytest.raises(ValueError):
        total([250], discount=110)
