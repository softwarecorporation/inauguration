def is_prime(n):
    i = 2
    while i * i <= n:
        if n % i == 0:
            return False
        i += 1
    return True


count = sum(is_prime(n) for n in range(2, 500001))
if count != 41538:
    raise SystemExit(1)
