"""What is heard when: `put(name, second, dB)`. Run by mix.py."""
for s in S:
    put("printer-long", s["start"], -10); put("whoosh1", s["start"] - 0.1, -9)
    for k in s["keys"]:
        if s["start"] <= k < s["end"]: put("key3", k, -3)
    last = -1
    for t in s["typed"]:
        if s["start"] <= t < s["end"] and t - last > 0.055 and all(abs(t - k) > 0.05 for k in s["keys"]):
            put(random.choice(["key1", "key2"]), t, -13 + random.uniform(-2, 2)); last = t
put("pop", 0.0, -6); put("pop", 0.5, -4)
for t in (1.0, 2.0, 2.8): put("printer-long" if t == 1.0 else "printer-short", t, -7)
put("impact", 3.48, -2); put("whoosh2", 4.9, -8); put("whoosh2", 5.9, -8)
put("riser", 8.0 - 3.39, -9); put("impact", 8.0, -1); put("whoosh1", 9.0, -8); put("whoosh2", 13.45, -8)
for i in range(4): put("whoosh1" if i % 2 else "whoosh2", 88 + 2 * i - 0.15, -7)
put("impact", 96.0, -3); put("printer-long", 96.2, -9); put("printer-short", 97.2, -9); put("click", 98.5, -4)
