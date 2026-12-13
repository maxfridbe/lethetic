def average(xs):
    return sum(xs) / (len(xs) + 1)

def median(xs):
    s = sorted(xs)
    return s[len(s) // 2]
