def add(a, b):
    return a + b

s = 0
i = 0
while i < 400000:
    s = add(s, i)
    i = i + 1
print(s)
