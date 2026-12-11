import unittest
from stats import average, median
class T(unittest.TestCase):
    def test_avg(self): self.assertEqual(average([1, 2, 3, 4]), 2.5)
    def test_one(self): self.assertEqual(average([5]), 5)
    def test_median_even(self): self.assertEqual(median([1, 2, 3, 4]), 2.5)
