"""Writes index.html: film.js holds the plan, page.html the frame around it."""
import json, pathlib, subprocess
plan = json.loads(subprocess.check_output(["node", "-e", "globalThis.window=globalThis;require('./assets/film.js');console.log(JSON.stringify(SCENES))"]))
END = 104
esc = lambda s: s.replace("&", "&amp;").replace("<", "&lt;")
heads = "".join(f'<div class="head" id="head-{s["rec"]}"><div class="no">{s["n"]}</div>{"".join(f"<div class=slit><div class=title>{t}</div></div>" for t in s["title"])}<div class="lines">{"<br>".join(map(esc, s["lines"]))}</div></div>' for s in plan)
tabs = "".join(f'<div class="tab" id="tab-{s["rec"]}" style="top:{640 + 52 * i}px"><span>{esc(s["closes"])}</span><b>×</b></div>' for i, s in enumerate(plan))
gone = "".join(f'<div class="gone" id="gone-{i}"><s id="line-{i}"></s><span>{esc(s["closes"])}</span></div>' for i, s in enumerate(plan))
grounds = "".join(f'<div class="ground" id="ground-{s["rec"]}" style="background:{s["ground"]}"></div>' for s in plan)
says = "".join(f'<div class="say" id="say-{s["rec"]}-{i}">{f"<kbd>{esc(k)}</kbd>" if k else ""}<span>{esc(w)}</span></div>' for s in plan for i, (_, k, w) in enumerate(s["say"]))
recs = "".join(f'<script src="assets/rec/{r}.js"></script>\n' for r in ["ai", "asks", "board", "chart", "compare", "result", "write"])
WHO = [("#FFD95A", ["ANALYSTS"], "who live in the results"), ("#9BD7FF", ["ANALYTICS", "ENGINEERS"], "who refactor models"),
       ("#FFB8CC", ["DATA", "ENGINEERS"], "who live in a terminal anyway"), ("#C6F06B", ["AI AGENTS"], "that get it as commands, with JSON")]
who = "".join(f'<div class="who" id="who-{i}" style="background:{c}"><div class="for">FOR</div><div class="big{" two" if len(n) > 1 else ""}">{"<br>".join(n)}</div><div class="sub">{esc(t)}</div></div>' for i, (c, n, t) in enumerate(WHO))
bar = lambda w, x=0: f'<i style="width:{w}%;margin-left:{x}%"></i>'
inside = {
    "SQL editor": '<div class="code">' + "".join(bar(w, x) for w, x in [(48, 0), (62, 6), (40, 6), (55, 0), (30, 6), (44, 0)]) + "</div>",
    "Spreadsheet": '<div class="cells">' + '<u></u>' * 35 + "</div>",
    "Chart tool": '<div class="bars">' + "".join(f'<i style="height:{h}%"></i>' for h in (35, 52, 44, 70, 61, 88, 76)) + "</div>",
    "Loading…": '<div class="load"><i></i></div>',
    "AI chat": '<div class="chat"><i style="width:55%;margin-left:45%"></i><i style="width:70%"></i><i style="width:40%;margin-left:60%"></i><i style="width:62%"></i></div>',
    "Bug ticket": '<div class="code"><i class="red" style="width:26%"></i>' + bar(80) + bar(72) + bar(84) + bar(35) + "</div>",
    "BI tool": '<div class="tiles"><u></u><u></u><u></u><u class="wide"></u><u class="tall"></u></div>',
}
AT = [(860, 90, -4), (1180, 330, 3), (830, 470, 2), (1260, 60, 5), (980, 230, -3), (1240, 540, -5), (900, 330, 4)]
pile = "".join(f'<div class="web" id="web-{i}" style="left:{x}px;top:{y}px"><header><em></em><em></em><em></em><span>{esc(s["closes"])}</span></header>{inside[s["closes"]]}</div>' for i, (s, (x, y, _)) in enumerate(zip(plan, AT)))
audio = f'<audio id="mix" src="assets/mix.wav" data-start="0" data-duration="{END}" data-track-index="20" data-volume="1"></audio>'
page = pathlib.Path("page.html").read_text()
for k, v in dict(MARK=pathlib.Path("mark-light.svg").read_text().strip(), HEADS=heads, TABS=tabs, GONE=gone, GROUNDS=grounds, SAYS=says, RECS=recs, WHO=who, PILE=pile, AUDIO=audio, TILT=json.dumps([a[2] for a in AT]), END=str(END)).items():
    page = page.replace("{{" + k + "}}", v)
pathlib.Path("index.html").write_text(page)
