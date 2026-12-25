def fib(n):
    return n if n < 2 else fib(n - 1) + fib(n - 2)


def main():
    x = fib(30)
    if x != 832040:
        raise SystemExit(1)
    a = [0] * 65
    total = 0
    for _ in range(4000):
        for i in range(1, 65):
            x = (x * 251 + 17) % 65536
            a[i] = x
        for i in range(2, 65):
            value, j = a[i], i
            while a[j - 1] > value:
                a[j] = a[j - 1]
                j -= 1
            a[j] = value
        for i in range(1, 65):
            total += i * a[i]
    if x != 41512 or total != 360774808576:
        raise SystemExit(1)


main()
