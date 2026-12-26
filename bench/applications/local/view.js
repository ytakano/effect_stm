"use strict";
(() => {
    const byId = name => document.getElementById(name);
    const data = JSON.parse(byId("payload").textContent);
    const labels = data.labels;
    const colours = {
        seq:"#27384a", direct:"#19794c", scan:"#647487",
        "ss-auto":"#005c9b", "ss-identity":"#a86503", "ss-cell":"#87449d", tl2:"#b53628"
    };
    const specs = {
        speedup:["同方式の 1 人比","倍", "処理時間を同じ方式の 1 人と比較。大きいほど速い。"],
        seq_x:["逐次 Rust 比","倍", "逐次 Rust の処理時間 ÷ 各方式の処理時間。1 倍を超えると逐次 Rust より速い。"],
        direct_x:["同人数の直接版比","倍", "同じ人数の直接更新の処理時間 ÷ 各方式の処理時間。逐次版では 1 人の直接更新が対照。"],
        process_ms:["処理時間","ms","候補生成・スレッド起動・更新と同期・終了を含む。小さいほど速い。"],
        kernel_ms:["更新区間","ms","実行準備後から最終応答までの更新とバッチ同期。小さいほど速い。"],
        kernel_speedup:["更新区間の 1 人比","倍","候補生成と起動・終了の時間を除いた同一方式の 1 人比。"],
        kernel_seq_x:["更新区間の逐次比","倍","逐次 Rust の更新時間 ÷ 各方式の更新時間。"],
        init_process_ms:["初期化＋処理","ms","状態を初めて作る費用を含め、事後検査を除く。"],
        init_process_speedup:["初期化＋処理の 1 人比","倍","初期化と処理の合計を同じ方式の 1 人と比較。"],
        wall_ms:["起動から終了まで","ms","初期化・処理・事後検査・出力を含む。"],
        wall_speedup:["全体の 1 人比","倍","起動から終了までの実時間を同じ方式の 1 人と比較。"],
        wall_seq_x:["全体の逐次比","倍","逐次 Rust の全体時間 ÷ 各方式の全体時間。"],
        generation_ms:["候補生成","ms","候補の作成と順序の決定。処理時間に含まれる。"],
        setup_ms:["準備と終了","ms","処理から候補生成と更新区間を引いた残り。スレッド起動・終了とバッファ準備を含む。"],
        init_ms:["入力と初期化","ms","初期状態の生成・検査と実行用の状態構築。"],
        post_ms:["回収と検査","ms","状態回収、費用・応答の検査、ハッシュ生成など。"],
        cpu_ms:["合計 CPU 時間","ms","プロセスのユーザー時間とシステム時間の合計。ワーカーの全員分を含む。"],
        rss_mib:["最大 RSS","MiB","プロセス全体の常駐メモリの最大値。"],
        requests_s:["処理率","提案/秒","提案数 ÷ 処理時間。正常な棄却も含む。大きいほど速い。"],
        changes_s:["実際の更新率","採択/秒","改善を採用した件数 ÷ 処理時間。大きいほど速い。"],
        conflicts:["競合回数","回","その入力全体の競合回数。提案を不採択とした回数は含まない。"]
    };
    const family = byId("family"), shape = byId("shape"), width = byId("width");
    const metric = byId("metric"), workers = byId("workers"), method = byId("method");
    const expanded = {};
    for (const [id, entry] of Object.entries(data.groups)) {
        const g = expanded[id] = {...entry};
        for (const [name, fields] of Object.entries(data.fields)) {
            g[name] = entry[name].map(items => Object.fromEntries(fields.map((key,i) => [key,items[i]])));
        }
    }
    const fmt = v => {
        if (v === null || v === undefined) return "—";
        if (v !== 0 && Math.abs(v) < 0.001) return v.toPrecision(3);
        return v.toLocaleString("ja-JP", {maximumSignificantDigits:5});
    };
    const pair = x => x.workers === (x.method === "seq" ? 1 : Number(workers.value));
    const current = () => expanded[[family.value,shape.value,width.value].join("-")];
    function choices(element, entries, initial) {
        element.replaceChildren(...entries.map(([key,label]) => new Option(label, key)));
        if (initial !== undefined) element.value = initial;
    }
    function controls() {
        const radio = family.value === "radio";
        byId("shape-label").textContent = radio ? "候補" : "時間窓";
        byId("size-label").textContent = radio ? "近隣局" : "訪問件数";
        choices(shape, radio ? [[4,"4 ch"],[16,"16 ch"],[32,"32 ch"]] : [["tight","12"],["loose","96"]],
                radio ? 32 : "tight");
        choices(width, (radio ? [8,32,64,128] : [8,16,32,64,128]).map(n => [n,n+(radio?" 局":" 件")]),128);
        choices(method, Object.entries(labels).filter(([key]) => radio || key !== "scan"), "ss-auto");
    }
    function table(id, columns, rows) {
        const wrap = document.createElement("div");
        wrap.className = "scroll";
        wrap.tabIndex = 0;
        const t = document.createElement("table");
        const header = t.createTHead().insertRow();
        for (const title of columns) {
            const cell = document.createElement("th");
            cell.scope = "col";
            cell.textContent = title;
            header.appendChild(cell);
        }
        const body = t.createTBody();
        for (const row of rows) {
            const tr = body.insertRow();
            for (const [i, value] of row.entries()) {
                const cell = tr.insertCell();
                cell.textContent = typeof value === "number" ? fmt(value) : (value ?? "—");
                if (i > 0) cell.className = "numeric";
            }
        }
        wrap.appendChild(t);
        byId(id).replaceChildren(wrap);
    }
    // The graph and the horizontal positions use the same scale.
    function draw(g, key, chosen) {
        const [title,unit,help] = specs[key];
        const ratio = unit === "倍";
        const values = g.summary.map(p=>p[key]).filter(Number.isFinite);
        if (ratio) values.push(1);
        const top = Math.max(1e-12,...values), low = Math.min(...values);
        const log = low > 0 && top/low > 25;
        const hi = log ? Math.ceil(Math.log10(top)) : (top>0 ? top*1.08 : 1);
        const lo = log ? Math.floor(Math.log10(low)) : 0;
        const fraction = v => ((log ? Math.log10(v) : v)-lo)/(hi-lo);
        const x = n => 74 + 65*(n-1);
        const y = v => 236 - fraction(v)*209;
        byId("metric-help").textContent = help + (log ? " 軸は対数目盛。" : " 軸は線形目盛。");
        let content = "";
        const ticks = log ? hi-lo : 4;
        for (let i=0; i<=ticks; ++i) {
            const v = log ? Math.pow(10,lo+i) : hi*i/ticks;
            const py = y(v);
            content += `<path d="M74 ${py}H464" stroke="#d6e1e4"/><text x="65" y="${py+5}" text-anchor="end">${fmt(v)}</text>`;
        }
        for (const n of [1,3,5,7]) {
            content += `<text x="${x(n)}" y="263" text-anchor="middle">${n}人</text>`;
        }
        if (ratio) content += `<path d="M74 ${y(1)}H464" stroke="#27384a" stroke-dasharray="5 5"/>`;
        const dots = [], bars = [];
        for (const active of chosen) {
            const id = active.method, colour = colours[id];
            const line = g.summary.filter(p => p.method === id);
            let last = null;
            for (const d of line) {
                const v = d[key];
                if (v == null) { last = null; continue; }
                const px=x(d.workers), py=y(v);
                if (last) content += `<path d="M${last[0]} ${last[1]}L${px} ${py}" stroke="${colour}" stroke-width="2.4"/>`;
                last = [px,py];
                dots.push(`<circle cx="${px}" cy="${py}" r="${pair(d)?5:3.3}" fill="${colour}" stroke="white" stroke-width="1"><title>${labels[id]} · ${d.workers}人 · ${fmt(v)} ${unit}</title></circle>`);
            }
            const v = active[key], marker = v == null ? "" :
                `<i style="left:${fraction(v)*100}%;background:${colour}"></i>`;
            const ref = ratio ? `<b style="left:${fraction(1)*100}%"></b>` : "";
            bars.push(`<div class="bar"><strong><span style="background:${colour}"></span>${labels[id]}</strong><div>${ref}${marker}</div><span>${fmt(v)}</span></div>`);
        }
        byId("chart").innerHTML = `<svg viewBox="0 0 490 278" role="img" aria-label="${title}の比較"><text x="74" y="15">${unit}</text>${content}${dots.join("")}</svg>`;
        byId("at-title").textContent = workers.value+" 人での比較（逐次は 1 人） · "+unit;
        byId("bars").innerHTML = bars.join("");
        table("values",["方式","人",title+" ("+unit+")","第1四分位","第3四分位","有効 / 予定",ratio?"1 倍超":"採択率 %"],
              chosen.map(d => [labels[d.method],d.workers,d[key],d[key+"_q1"],d[key+"_q3"],
                              (ratio ? d[key+"_n"] : d.ok)+" / "+d.total,ratio ? d[key+"_wins"] : d.adopt_pct]));
    }
    function quality(g) {
        const series = g.quality.map(([seed,costs])=> costs.map(x=>costs[0] ? 100*(1-x/costs[0]) : 0));
        if (!series.length) return;
        const n = series[0].length-1;
        const stats = series[0].map((_,i) => {
            const values = series.map(line=>line[i]).sort((a,b)=>a-b);
            const k=values.length, mid=(values[Math.floor(k/2)]+values[Math.floor((k-1)/2)])/2;
            return [values[0],mid,values[k-1]];
        });
        const max = Math.max(1,...stats.map(t=>t[2]));
        const x = i => 58+i*394/n, y=v=>224-v*188/max;
        const points = k => stats.map((t,i)=>x(i)+","+y(t[k]));
        let lines = "";
        for (let i=0;i<=4;i++) {
            const v=max*i/4;
            lines += `<path d="M58 ${y(v)}H452" stroke="#d6e1e4"/><text x="51" y="${y(v)+5}" text-anchor="end">${v.toFixed(1)}</text>`;
            lines += `<text x="${x(n*i/4)}" y="249" text-anchor="middle">${n*i/4}</text>`;
        }
        byId("progression").innerHTML = `<svg viewBox="0 0 480 281" role="img" aria-label="初期からの費用削減率"><text x="58" y="18">費用削減率 (%)</text>${lines}
        <polygon points="${points(0).concat(points(2).reverse()).join(" ")}" fill="#69cfb4" opacity=".36"/>
        <polyline points="${points(1).join(" ")}" stroke="#00695d" stroke-width="3" fill="none"/>
        <text x="255" y="275" text-anchor="middle">ラウンド</text></svg>`;
        table("quality-table", ["seed","開始","終了","採択数","削減 %"],g.samples.filter(p=>p.method==="seq")
          .map(p=>[String(p.seed),p.initial_cost,p.final_cost,p.changes,p.improvement_pct]));
    }
    function raw() {
        const rows = current().samples.filter(p=>pair(p) && p.method===method.value);
        table("raw", ["seed","状態","処理 ms","更新 ms","1 人比","逐次比","全体 ms","改善","棄却","競合"],
              rows.map(p=>[String(p.seed),p.status,p.process_ms,p.kernel_ms,p.speedup,p.seq_x,p.wall_ms,p.changes,p.rejected,p.conflicts]));
    }
    function render() {
        const g = current();
        const chosen = g.summary.filter(pair);
        for (const element of document.querySelectorAll(".current,#selected")) element.textContent=g.title;
        draw(g,metric.value,chosen);
        raw();
        quality(g);
        table("count-row", ["方式","延べ読取","異なる語数","検証","走査項目","CAS"],
              g.counts.map(p=>[labels[p.method],p.read_calls,p.distinct_words_per_request,p.validations_per_request,
                               p.scanned_per_request,p.cas_per_request]));
        table("footprint", ["通常版","実装","ストア B","作業領域 B / 人","読取上限","確定書込上限"],
              chosen.filter(p=>p.method!=="seq").map(p=>[labels[p.method],p.backend_id,p.store_bytes,p.context_bytes,p.read_words,p.write_words]));
        table("latencies",["方式","人","seed","判定","標本","p50","p99","成功 p50","成功 p99"],
              g.diagnostic.map(p=>[labels[p.method],p.workers,String(p.seed),p.status,p.samples,p.p50_ns,p.p99_ns,p.ok_p50_ns,p.ok_p99_ns]));
    }
    byId("download").addEventListener("click",()=>{
        const g=current();
        const selected = ["case","choices","shape","width"];
        const prefix = selected.map(k=>g[k]);
        const csv = [selected.concat(data.fields.samples),...data.groups[g.index].samples.map(items=>prefix.concat(items))]
            .map(row=>row.map(v=>v ?? "NA").join(",")).join("\r\n")+"\r\n";
        const href = URL.createObjectURL(new Blob([csv],{type:"text/csv;charset=utf-8"}));
        const a=document.createElement("a");
        a.href=href;
        a.download="local-search-"+g.index+".csv";
        a.click();
        setTimeout(()=>URL.revokeObjectURL(href),500);
    });
    choices(metric, Object.keys(specs).map(k=>[k,specs[k][0]]));
    family.addEventListener("change",()=>{controls();render();});
    method.addEventListener("change",raw);
    for (const el of [width,shape,metric,workers]) el.addEventListener("change",render);
    controls();
    render();
})();
