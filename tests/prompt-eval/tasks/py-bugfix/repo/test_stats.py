import unittest
from stats import average
class T(unittest.TestCase):
    def test_avg(self): self.assertEqual(average([2, 4, 6]), 4)
if __name__ == "__main__": unittest.main()
