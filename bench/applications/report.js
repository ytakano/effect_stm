const byId = id => document.getElementById(id);
const inputs = byId("inputs"), metric = byId("metric"), methods = byId("methods");
const limit = byId("limit"), bars = byId("plotbody");
const fmt = new Intl.NumberFormat("ja-JP", { maximumSignificantDigits: 4 });
function filter() {
    document.querySelectorAll("#grid tbody tr").forEach(row => {
        row.hidden = (limit.checked && row.dataset.input !== inputs.value) ||
            (methods.value && row.dataset.method !== methods.value);
    });
}
function quality() {
    const div = byId("curve");
    if (!div) return;
    const samples = data.curves.filter(d => d.label === inputs.value);
    const title = div.previousElementSibling;
    title.hidden = div.nextElementSibling.hidden = div.hidden = !samples.length;
    if (!samples.length) return;
    const groups = new Map();
    for (const d of samples) {
        if (!groups.has(d.id)) groups.set(d.id, []);
        groups.get(d.id).push(d);
    }
    const max = Math.max(1, ...samples.map(d => d.elapsed_ns));
    const colors = {"ss-auto":"#00695d","ss-cell":"#c24c2a","upstream":"#194477","ss-identity":"#8052ad"};
    const svg = document.createElementNS("http://www.w3.org/2000/svg","svg");
    svg.setAttribute("viewBox","0 0 790 240");
    function draw(tag, attrs, text) {
        const elm = document.createElementNS(svg.namespaceURI, tag);
        for (const [k,v] of Object.entries(attrs)) elm.setAttribute(k,v);
        if (text) elm.textContent = text;
        svg.append(elm);
        return elm;
    }
    const goal = samples[0].goal === samples[0].excess ? 100 : 70;
    for (const pct of new Set([0, 50, goal, 100])) {
        const y = 198 - 1.7*pct;
        draw("path", {d:"M60 "+y+" H770",stroke:pct===goal?"#9a5845":"#c7d5d5","stroke-dasharray":pct===goal?"5,5":"none"});
        draw("text",{x:10,y:y+5},pct+"%");
    }
    for (const i of [0,1,2,3,4]) {
        draw("text",{x:i*171+48,y:225},fmt.format(max*i/4e6));
    }
    for (const run of groups.values()) {
        const points = run.map(d => [60+710*d.elapsed_ns/max,198-170*d.excess/(run[0].excess || 1)]);
        const color = colors[run[0].method];
        draw("polyline",{points:points.map(p=>p.join(",")).join(" "),stroke:color,fill:"none",opacity:.55});
        points.forEach(([cx,cy], i) => {
            const dot = draw("circle",{cx,cy,r:3,fill:color});
            const hint = document.createElementNS(svg.namespaceURI,"title");
            hint.textContent = run[i].method+" · "+run[i].workers+"人 · seed "+run[i].seed+" · "+fmt.format(run[i].elapsed_ns/1e6)+" ms";
            dot.append(hint);
        });
    }
    div.replaceChildren(svg);
    for (const [name,color] of Object.entries(colors)) {
        const item = document.createElement("strong");
        item.style.color = color;
        item.textContent = "● "+name+"　";
        div.append(item);
    }
}
function plot() {
    const all = data.chart.filter(d => d.label === inputs.value);
    for (const option of metric.options) option.disabled = !all.some(d => d[option.value] != null);
    if (metric.selectedOptions[0]?.disabled) metric.value = "time";
    const max = Math.max(...all.map(d => d[metric.value] || 0)) || 1;
    bars.replaceChildren();
    for (const d of all) {
        const value = d[metric.value], row = document.createElement("div");
        row.className = "bar";
        const label = document.createElement("span"), bar = document.createElement("i");
        const num = document.createElement("b");
        label.textContent = d.method+" · "+Math.max(d.workers,d.copies);
        bar.style.width = (100*(value || 0)/max)+"%";
        if (d.method === "ss-auto") bar.className = "highlight";
        num.textContent = value === null ? "—" : fmt.format(value);
        row.append(label,bar,num);
        bars.append(row);
    }
    quality();
    filter();
}
inputs.value = data.first;
inputs.onchange = metric.onchange = plot;
limit.onchange = methods.onchange = filter;
plot();
