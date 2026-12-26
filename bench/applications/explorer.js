function drawBenchmarks(data) {
    const $ = id => document.getElementById(id);
    const category=$("scope"), input=$("input"), metric=$("metric"), bars=$("bars");
    const format=new Intl.NumberFormat("ja-JP",{maximumSignificantDigits:4});
    const names={
        "ss-auto":"SS 自動", "ss-cell":"SS セル別", "ss-identity":"SS 恒等表",
        upstream:"上流", seq:"逐次 Rust", staged:"段階別逐次", mutex:"Mutex",
        fast:"fast-stm", direct:"直接更新", tl2:"TL2", norec:"NOrec", mod:"MØD", kasim:"KaSim",
        serial:"逐次", global:"全域", static:"静的", aligned:"整列", distributed:"分散",
        g2:"元の G2", components:"成分分割", pipe:"役割分担", draw:"抽選専任",
        trace:"記録専任", plain:"分割なし", mixed:"役割＋分割"
    };
    function select(el, entries) {
        const old=el.value;
        el.replaceChildren(...entries.map(([k,v])=>new Option(v,k)));
        if (entries.some(([k])=>k===old)) el.value=old;
    }
    function refresh() {
        const rows=data.series[category.value][input.value];
        const unit=metric.value;
        const positive=rows.filter(d=>Number.isFinite(d[unit]));
        const reference=unit.endsWith("_ratio");
        const max=Math.max(...positive.map(d=>d[unit]),reference ? 1 : 0) || 1;
        bars.replaceChildren();
        for (const d of rows) {
            if (unit.endsWith("_ratio") && !d[unit]) continue;
            const value=d[unit];
            const line=document.createElement("div");
            const name=document.createElement("span"), bg=document.createElement("span");
            const fill=document.createElement("span"), number=document.createElement("strong");
            const status=document.createElement("small");
            line.className="line";
            name.textContent=(names[d.method] || d.method)+" · "+Math.max(d.workers,d.copies);
            name.title=d.method;
            bg.className="track";
            fill.style.width=(100*(value || 0)/max)+"%";
            if (d.method==="ss-auto" || input.value.endsWith("SS 自動")) fill.className="auto";
            bg.append(fill);
            if (reference) {
                const one=document.createElement("i");
                one.style.left=100/max+"%";
                bg.append(one);
            }
            number.textContent=Number.isFinite(value)?format.format(value):"—";
            let meta=d.ok+"/"+d.planned;
            if (reference && !unit.endsWith("_issue_ratio")) {
                const stem=unit.slice(0,-5);
                meta=d[stem+"pairs"]+" 対";
                number.title="Q1 "+format.format(d[stem+"q1"])+"　Q3 "+format.format(d[stem+"q3"]);
            }
            status.textContent=meta;
            status.title=d.reasons;
            line.append(name,bg,number,status);
            bars.append(line);
        }
        $("readout").textContent=data.descriptions[category.value]+"　"+data.metrics[unit][1]+
            (reference && !unit.endsWith("_issue_ratio")?" 右端は完了対の数。数値にカーソルを置くと四分位点を表示します。":
                " 右端は正常完了数 / 予定数。— は未達・初期達成・適用外など。");
    }
    function chooseMetric() {
        const rows=data.series[category.value][input.value];
        const visible=Object.entries(data.metrics).filter(([k])=>rows.some(d=>Number.isFinite(d[k])));
        const priority=["total_ms","wall_ms","p99_ns","group_rss_mib","observed_wall_ms","trajectories_s"];
        const rank=k=>priority.includes(k)?priority.indexOf(k):priority.length;
        visible.sort(([k],[v])=>rank(k)-rank(v));
        select(metric,visible.map(([k,v])=>[k,v[0]]));
        refresh();
    }
    function chooseInput() {
        const keys=Object.keys(data.series[category.value]);
        select(input,keys.map(k=>[k,k]));
        const example=keys.find(k=>k.includes("1,000,000") && k.includes("元の")) ||
            keys.find(k=>k.startsWith("分岐") && k.includes("16,384") && k.includes("N/16") && k.endsWith("SS 自動")) ||
            keys.find(k=>k.includes("128²") && k.includes("jitter")) ||
            keys.find(k=>k.includes("16,384") && k.includes("環"));
        if (example) input.value=example;
        metric.replaceChildren();
        chooseMetric();
    }
    select(category,Object.keys(data.series).map(k=>[k,k]));
    category.value=Object.keys(data.series).find(k=>k.startsWith("H2")) || category.value;
    category.onchange=chooseInput;
    input.onchange=chooseMetric;
    metric.onchange=refresh;
    for (const a of document.querySelectorAll("a[data-series]")) {
        a.addEventListener("click",()=>{
            category.value=Object.keys(data.series).find(k=>k.includes(a.dataset.series)) || category.value;
            chooseInput();
        });
    }
    chooseInput();
}
