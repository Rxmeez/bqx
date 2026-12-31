"""What is heard when: `put(name, second, dB)`. Run by mix.py."""
for s in S:
    put("whoosh1", s["start"] - 0.1, -7); put("click", s["start"] + 1.2, -2); put("whoosh2", s["start"] + 1.45, -14)
    for k in s["keys"]:
        if s["start"] <= k < s["end"]: put("key3", k, -3)
    last = -1
    for t in s["typed"]:
        if s["start"] <= t < s["end"] and t - last > 0.055 and all(abs(t - k) > 0.05 for k in s["keys"]):
            put(random.choice(["key1", "key2"]), t, -13 + random.uniform(-2, 2)); last = t
for i, t in enumerate((1.0, 1.75, 2.5, 3.0, 3.5, 4.0, 4.5)): put("impact" if i == 6 else "click", t, -9 if i == 6 else -1); put("pop", t, -6)
put("whoosh1", 5.4, -10); put("whoosh2", 7.35, -5); put("riser", 8.0 - 3.39, -9); put("impact", 8.0, -1); put("whoosh1", 8.7, -9)
for t in (9.5, 10.5, 11.5, 12.5): put("click", t, -3)
put("whoosh2", 13.4, -8); put("pop", 54.9, -1)
for i in range(4): put("whoosh1" if i % 2 else "whoosh2", 88 + 2 * i - 0.15, -7)
put("impact", 96.0, -3)
for i in range(7): put("key2", 96.75 + i * 0.25, -4)
put("whoosh1", 98.4, -8); put("click", 99.0, -4)
