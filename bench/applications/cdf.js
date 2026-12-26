function drawDistributions(data) {
    const $ = id => document.getElementById(id);
    const model = $("cdf-model"), metric = $("cdf-metric"), time = $("cdf-time");
    const colors = {"ss-auto":"#00695d", kasim:"#963a22", mod:"#194477", theory:"#716681"};
    const methods = {"ss-auto":"SS 自動", kasim:"KaSim", mod:"MØD", theory:"理論値"};
    const format = new Intl.NumberFormat("ja-JP",{maximumFractionDigits:3});
    const svg = $("cdf");
    function add(tag,attrs,text) {
        const el = document.createElementNS(svg.namespaceURI,tag);
        for (const [k,v] of Object.entries(attrs)) el.setAttribute(k,v);
        if (text !== undefined) el.textContent = text;
        svg.append(el);
        return el;
    }
    function fill(select,values,names={}) {
        const value = select.value;
        select.replaceChildren(...values.map(v=>new Option(names[v] || v,v)));
        if (values.includes(value)) select.value=value;
    }
    function plot() {
        const panel = data.chart[model.value][metric.value][time.value];
        const holding = metric.value === "wait";
        const max = Math.max(1,...Object.values(panel).map(line => line[line.length-1][0]));
        const x = v => 81+v*643/max;
        const y = v => 288-v*258;
        svg.replaceChildren();
        for (const v of [0,.25,.5,.75,1]) {
            add("path",{d:"M81 "+y(v)+"H724",stroke:"#c4d4d4",fill:"none"});
            add("text",{x:74,y:y(v)+5,"text-anchor":"end"},(v*100)+"%");
        }
        const marks = new Set(Array.from({length:6},(_,i)=>holding?i*max/5:Math.round(i*max/5)));
        for (const v of marks) {
            add("text",{x:x(v),y:315,"text-anchor":"middle"},format.format(v));
        }
        add("text",{x:394,y:347,"text-anchor":"middle"},data.metrics[metric.value]);
        const legend = $("cdf-legend");
        legend.replaceChildren();
        for (const [method, points] of Object.entries(panel)) {
            const color = colors[method], item=document.createElement("span");
            item.style.color=color;
            item.textContent="● "+methods[method]+"　";
            legend.append(item);
            const dims = holding ?
                points.map(([a,b]) => "L"+x(a)+" "+y(b)).join("") :
                points.map(([a,b]) => "H"+x(a)+"V"+y(b)).join("");
            add("path",{d:"M81 288"+dims+"H724",stroke:color,fill:"none",
                opacity:.9,"stroke-width":method==="ss-auto"?3.5:2.5,
                "stroke-dasharray":({"mod":"3,3","theory":"4,3","kasim":"9,4"})[method]||"none"});
        }
        const note = $("cdf-note");
        if (holding) {
            note.textContent="各方式 4,096 軌道。待ち時間が横軸の値以下となる割合。0.025 刻みで時刻 8 までを描画。理論曲線は指数分布。";
        } else {
            const primary = ["free","ones"].includes(metric.value);
            note.textContent="各方式 1,024 軌道。横軸の値以下となる累積割合。" +
                (primary?"この観測量を参加判定に使用。":"この観測量は記述用の副指標。参加判定には使用しない。");
        }
        svg.setAttribute("aria-label",model.value+"、"+data.metrics[metric.value]+
            (holding?"":"、時刻 "+time.value)+" の累積分布");
    }
    function chooseTime() {
        const times = Object.keys(data.chart[model.value][metric.value]);
        fill(time,times);
        time.parentElement.hidden = times[0] === "0";
        plot();
    }
    function chooseMetric() {
        fill(metric,Object.keys(data.chart[model.value]),data.metrics);
        if (data.chart[model.value].ones) metric.value="ones";
        if (data.chart[model.value].free) metric.value="free";
        chooseTime();
    }
    fill(model,Object.keys(data.chart));
    model.value=Object.keys(data.chart).find(key=>data.chart[key].ones) || model.value;
    model.onchange=chooseMetric;
    metric.onchange=chooseTime;
    time.onchange=plot;
    chooseMetric();
}
