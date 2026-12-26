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
        speedup:["同方式の 1 スレッド比","倍", "処理時間を同じ方式の 1 スレッドと比較。大きいほど速い。"],
        seq_x:["逐次 Rust 比","倍", "逐次 Rust の処理時間 ÷ 各方式の処理時間。1 倍を超えると逐次 Rust より速い。"],
        direct_x:["同一並列度の直接版比","倍", "同じスレッド数の直接更新の処理時間 ÷ 各方式の処理時間。逐次版では 1 スレッドの直接更新が対照。"],
        cell_x:["SS セル別比","倍","同じスレッド数の SS セル別の処理時間 ÷ 各方式の処理時間。"],
        identity_x:["SS 恒等表比","倍","同じスレッド数の SS 恒等表の処理時間 ÷ 各方式の処理時間。"],
        auto_x:["SS 自動比","倍","同じスレッド数の SS 自動の処理時間 ÷ 各方式の処理時間。"],
        scan_x:["候補別走査比","倍","近隣を候補ごとに読み直す直接版の処理時間 ÷ 同じスレッド数の各方式の処理時間。"],
        process_ms:["処理時間","ms","候補生成・追加スレッドの起動と終了・更新・同期を含む。小さいほど速い。"],
        kernel_ms:["更新区間","ms","実行準備後から最終応答までの更新とバッチ同期。小さいほど速い。"],
        kernel_speedup:["更新区間の 1 スレッド比","倍","候補生成と起動・終了の時間を除いた同一方式の 1 スレッド比。"],
        kernel_seq_x:["更新区間の逐次比","倍","逐次 Rust の更新時間 ÷ 各方式の更新時間。"],
        init_process_ms:["初期化＋処理","ms","状態を初めて作る費用を含め、事後検査を除く。"],
        init_process_speedup:["初期化＋処理の 1 スレッド比","倍","初期化と処理の合計を同じ方式の 1 スレッドと比較。"],
        init_process_seq_x:["初期化＋処理の逐次比","倍","初期化と処理の合計を逐次 Rust と比較。"],
        wall_ms:["起動から終了まで","ms","初期化・処理・事後検査・出力を含む。"],
        wall_speedup:["全体の 1 スレッド比","倍","起動から終了までの実時間を同じ方式の 1 スレッドと比較。"],
        wall_seq_x:["全体の逐次比","倍","逐次 Rust の全体時間 ÷ 各方式の全体時間。"],
        generation_ms:["候補生成","ms","候補の作成と順序の決定。処理時間に含まれる。"],
        setup_ms:["準備と終了","ms","処理から候補生成と更新区間を引いた残り。追加スレッドの起動・終了と全員のバッファ準備を含む。"],
        init_ms:["入力と初期化","ms","初期状態の生成・検査と実行用の状態構築。"],
        post_ms:["回収と検査","ms","状態回収、費用・応答の検査、ハッシュ生成など。"],
        cpu_ms:["合計 CPU 時間","ms","プロセスのユーザー時間とシステム時間の合計。ワーカーの全員分を含む。"],
        rss_mib:["最大 RSS","MiB","プロセス全体の常駐メモリの最大値。"],
        requests_s:["処理率","提案/秒","提案数 ÷ 処理時間。正常な棄却も含む。大きいほど速い。"],
        changes_s:["実際の更新率","採択/秒","改善を採用した件数 ÷ 処理時間。大きいほど速い。"],
        conflicts:["競合回数","回","その入力全体の競合回数。提案を不採択とした回数は含まない。"]
    };
    let focus = "";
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
        if (Number.isInteger(v)) return v.toLocaleString("ja-JP");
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
        focus = "";
        const radio = family.value === "radio";
        byId("shape-label").textContent = radio ? "候補" : "時間窓";
        byId("size-label").textContent = radio ? "近隣局" : "訪問件数";
        choices(shape, radio ? [[4,"4 ch"],[16,"16 ch"],[32,"32 ch"]] : [["tight","12"],["loose","96"]],
                radio ? 32 : "tight");
        choices(width, (radio ? [8,32,64,128] : [8,16,32,64,128]).map(n => [n,n+(radio?" 局":" 件")]),128);
        choices(method, Object.entries(labels).filter(([key]) => radio || key !== "scan"), "ss-auto");
        const keys = Object.keys(specs).filter(key => radio || key !== "scan_x");
        choices(metric, keys.map(k=>[k,specs[k][0]]), keys.includes(metric.value) ? metric.value : "speedup");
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
        const byWidth = byId("axis").value === "width";
        const group = byWidth ? Object.values(expanded).filter(entry => entry.case === g.case &&
            entry.shape === g.shape && entry.choices === g.choices).sort((a,b)=>a.width-b.width) : [g];
        const source = byWidth ? group.flatMap(entry => entry.summary.filter(pair).map(p=>({...p, width:entry.width}))) : g.summary;
        const caption = g.case === "radio" ? "近隣局数" : "1 台の訪問件数";
        byId("axis-title").textContent = byWidth ? caption+"による変化（横軸は対数）" : "ワーカー数による変化";
        const values = source.map(p=>p[key]).filter(Number.isFinite);
        if (ratio) values.push(1);
        const top = Math.max(1e-12,...values), low = Math.min(...values);
        const log = low > 0 && top/low > 25;
        const step0 = values.some(v=>v>0) ? top/4 : 0.25;
        const power = 10**Math.floor(Math.log10(step0));
        const step = power*[1,1.25,1.5,2,2.5,3,4,5,6,8,10].find(n=>power*n>=step0);
        const hi = log ? Math.ceil(Math.log10(top)) : step*4;
        const lo = log ? Math.floor(Math.log10(low)) : 0;
        const fraction = v => ((log ? Math.log10(v) : v)-lo)/(hi-lo);
        const x = n => 74 + 390*(byWidth ? Math.log2(n/8)/4 : (n-1)/6);
        const horizontal = d => byWidth ? d.width : d.workers;
        const position = n => byWidth ? n+(g.case === "radio"?"局":"件") : n+" 本";
        const tick = v => {
            const rounded = Number(v.toPrecision(4));
            if (rounded >= 100000 || (v > 0 && v < 0.001)) {
                return rounded.toExponential().replace("e+", "e");
            }
            return fmt(rounded);
        };
        const y = v => 236 - fraction(v)*209;
        byId("metric-help").textContent = help + (log ? " 縦軸は対数目盛。" : " 縦軸は線形目盛。");
        let content = "";
        const ticks = log ? hi-lo : 4;
        for (let i=0; i<=ticks; ++i) {
            const v = log ? Math.pow(10,lo+i) : hi*i/ticks;
            const py = y(v);
            content += `<path d="M74 ${py}H464" stroke="#d6e1e4"/><text x="65" y="${py+5}" text-anchor="end">${tick(v)}</text>`;
        }
        for (const n of (byWidth ? group.map(entry=>entry.width) : [1,3,5,7])) {
            content += `<text x="${x(n)}" y="263" text-anchor="middle">${position(n)}</text>`;
        }
        if (ratio) content += `<path d="M74 ${y(1)}H464" stroke="#27384a" stroke-dasharray="5 5"/>`;
        const dots = [], bars = [];
        for (const active of chosen) {
            const id = active.method, colour = colours[id];
            const line = source.filter(p => p.method === id);
            const emphasis = focus && focus!==id ? 0.10 : 1;
            let last = null;
            for (const d of line) {
                const v = d[key];
                if (v == null) { last = null; continue; }
                const px=x(horizontal(d)), py=y(v);
                const highlighted=byWidth ? d.width===g.width : pair(d);
                if (last) content += `<path d="M${last[0]} ${last[1]}L${px} ${py}" stroke="${colour}" stroke-width="${focus===id?3.6:2.4}" opacity="${emphasis}"/>`;
                last = [px,py];
                dots.push(`<circle cx="${px}" cy="${py}" opacity="${emphasis}" r="${highlighted?5:3.3}" fill="${colour}" stroke="white" stroke-width="1"><title>${labels[id]} · ${position(horizontal(d))} · ${fmt(v)} ${unit}</title></circle>`);
            }
            const v = active[key], marker = v == null ? "" :
                `<i style="left:${fraction(v)*100}%;background:${colour}"></i>`;
            const ref = ratio ? `<b style="left:${fraction(1)*100}%"></b>` : "";
            bars.push(`<div class="bar"><button type="button" class="line" aria-pressed="${focus===id}" data-series="${id}"><span style="background:${colour}"></span>${labels[id]}</button><div>${ref}${marker}</div><span>${fmt(v)}</span></div>`);
        }
        byId("chart").innerHTML = `<svg viewBox="0 0 490 278" role="img" aria-label="${title}の比較"><text x="74" y="15">${unit}</text>${content}${dots.join("")}</svg>`;
        byId("at-title").textContent = workers.value+" スレッドでの比較（逐次は 1 スレッド） · "+unit;
        byId("bars").innerHTML = bars.join("");
        for (const control of byId("bars").querySelectorAll("button")) {
            control.addEventListener("click",()=>{
                const id=control.dataset.series;
                focus=focus===id?"":id;
                draw(g,key,chosen);
                byId("bars").querySelector('[data-series="'+id+'"]').focus({preventScroll:true});
            });
        }
        table("values",["方式","スレッド",title+" ("+unit+")","第1四分位","第3四分位","有効 / 予定",ratio?"1 倍超":"採択率 %"],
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
          .map(p=>[String(p.seed),p.initial_cost,p.final_cost,p.changes,p.improvement_pct?.toFixed(4)]));
    }
    function raw() {
        const rows = current().samples.filter(p=>pair(p) && p.method===method.value);
        table("raw", ["seed","状態","処理 ms","更新 ms","1 スレッド比","逐次比","全体 ms","改善","棄却","競合"],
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
        table("footprint", ["通常版","実装","ストア B","作業領域 B / スレッド","読取上限","確定書込上限"],
              chosen.filter(p=>p.method!=="seq").map(p=>[labels[p.method],p.backend_id,p.store_bytes,p.context_bytes,p.read_words,p.write_words]));
        table("latencies",["方式","スレッド","seed","判定","標本","p50","p99","成功 p50","成功 p99"],
              g.diagnostic.map(p=>[labels[p.method],p.workers,String(p.seed),p.status,p.samples,p.p50_ns,p.p99_ns,p.ok_p50_ns,p.ok_p99_ns]));
    }
    function saveCSV(groups, kind, name) {
        const selected = ["case","size","choices","shape","width"];
        if (!data.fields[kind].includes("rounds")) selected.push("rounds");
        const rows = groups.flatMap(g=>{
            const prefix = selected.map(k=>g[k]);
            return data.groups[g.index][kind].map(items=>prefix.concat(items));
        });
        const csv = [selected.concat(data.fields[kind]),...rows]
            .map(row=>row.map(v=>v ?? "NA").join(",")).join("\r\n")+"\r\n";
        const href = URL.createObjectURL(new Blob([csv],{type:"text/csv;charset=utf-8"}));
        const a=document.createElement("a");
        a.href=href;
        a.download="local-search-"+name+".csv";
        a.click();
        setTimeout(()=>URL.revokeObjectURL(href),500);
    }
    byId("download").addEventListener("click",()=>saveCSV([current()],"samples",current().index));
    for (const kind of ["summary","samples","diagnostic","counts"]) {
        byId("download-"+kind).addEventListener("click",()=>saveCSV(Object.values(expanded),kind,kind));
    }
    family.addEventListener("change",()=>{controls();render();});
    method.addEventListener("change",raw);
    for (const el of [width,shape,metric,workers,byId("axis")]) el.addEventListener("change",render);
    controls();
    render();
})();
