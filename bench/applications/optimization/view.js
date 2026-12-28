"use strict";
(() => {
    const data = JSON.parse(document.getElementById("measurements").textContent);
    const format = new Intl.NumberFormat("ja-JP", {maximumSignificantDigits: 5});
    const comparators = {pass:"合格", hold:"保留", reject:"見送り"};
    const labels = {...data.labels, ...comparators};
    function show(value) {
        if (value === null || value === undefined) return "—";
        if (typeof value === "number") return format.format(value);
        return labels[value] ?? value;
    }
    function element(name, text, css) {
        const item = document.createElement(name);
        if (text !== undefined) item.textContent = text;
        if (css) item.className = css;
        return item;
    }
    function cell(row, field, scale) {
        const value = row[field];
        if (scale === "ci" || scale === "delta") {
            const delta = scale === "delta";
            const number = key => {
                const n = row[field+"_"+key];
                if (n == null) return "—";
                const number = n * (delta ? 100 : 1);
                return (delta && number > 0 ? "+" : "") + show(number);
            };
            const td = element("td", number("median"), "numeric");
            if (row[field+"_low"] != null) {
                td.append(element("small", "["+number("low")+" – "+number("high")+"]"));
            } else if (row[field+"_n"]) {
                td.append(element("small", "有効 "+row[field+"_n"]+" 対"));
            }
            return td;
        }
        const td = element("td", undefined, typeof value === "number" ? "numeric" : "");
        if (Object.hasOwn(comparators, value)) {
            td.append(element("span", show(value), "badge "+value));
        } else if (scale === "pct" && value != null) {
            td.textContent = show(value * 100) + "%";
        } else {
            td.textContent = show(value);
        }
        return td;
    }
    function build(id, config) {
        const target = document.getElementById(id);
        const rows = config.rows.map(items => Object.fromEntries(config.keys.map((k,i) => [k,items[i]])));
        const toolbar = element("div", undefined, "toolbar");
        const report = element("output");
        report.setAttribute("aria-live", "polite");
        const wrap = element("div", undefined, "scroll");
        wrap.tabIndex = 0;
        wrap.setAttribute("role", "region");
        wrap.setAttribute("aria-label", config.title);
        const choices = {};
        function compactAxis(row) {
            const input = row.input == null ? "" : " "+show(row.input);
            if (row.app) {
                const title = element("td", show(row.app)+input, "compact-axis");
                title.append(element("small", show(row.comparison)+" · "+show(row.method)+" · "+row.workers+"人"));
                if (row.decision) title.append(element("span", show(row.decision), "badge "+row.decision));
                return title;
            }
            const title = element("td", show(row.engine)+" · "+show(row.variant), "compact-axis");
            title.append(element("small", "R="+row.capacity+" W="+row.writes));
            title.append(element("small", show(row.pattern)+" · "+row.words+"語 "+row.passes+"周"));
            return title;
        }
        let key = null, descending = false;
        function option(title, items, all, start) {
            const label = element("label", title);
            const select = element("select");
            if (all) select.add(new Option("すべて", ""));
            for (const item of items) select.add(new Option(show(item), item));
            if (start != null) select.value = start;
            select.onchange = () => { key = null; draw(); };
            label.append(select);
            toolbar.append(label);
            return select;
        }
        const view = option("指標", Object.keys(config.views), false);
        for (const [field, title, start] of config.filters) {
            const values = Array.from(new Set(rows.map(r => r[field]).filter(x => x != null)));
            if (values.every(x => typeof x === "number")) values.sort((a,b) => a-b);
            choices[field] = option(title, values, true, start);
        }
        const clear = element("button", "絞り込みを解除", "clear");
        clear.onclick = () => {
            for (const choice of Object.values(choices)) choice.value = "";
            key = null;
            draw();
        };
        toolbar.append(clear, report);
        target.replaceChildren(toolbar, wrap);
        function draw(focus) {
            const fields = [...config.axes, ...config.views[view.value]];
            const selected = rows.filter(r => Object.entries(choices)
                .every(([field, choice]) => choice.value === "" || String(r[field]) === choice.value));
            if (key) selected.sort((a,b) => {
                const l = a[key], r = b[key];
                if (l == null || r == null) return Number(l == null) - Number(r == null);
                return (descending ? -1 : 1) * (l < r ? -1 : l > r ? 1 : 0);
            });
            report.textContent = show(selected.length)+" / "+show(rows.length)+" 件";
            if (!selected.length) {
                wrap.replaceChildren(element("p", "該当する組合せがありません。絞り込みを解除して選び直せます。","note"));
                return;
            }
            const table = element("table");
            table.setAttribute("aria-label", config.title+"　"+view.value);
            const head = table.createTHead().insertRow();
            const condition = element("th", "条件", "compact-axis");
            condition.scope = "col";
            head.append(condition);
            let active;
            for (const [i, [field, title, scale]] of fields.entries()) {
                const sort = scale === "ci" || scale === "delta" ? field+"_median" : field;
                const th = element("th");
                if (i < config.axes.length) th.className = "axis";
                th.scope = "col";
                const button = element("button", title);
                if (key === sort) {
                    th.setAttribute("aria-sort", descending ? "descending" : "ascending");
                    active = button;
                }
                button.onclick = () => {
                    descending = key === sort && !descending;
                    key = sort;
                    draw(true);
                };
                th.append(button);
                head.append(th);
            }
            const body = table.createTBody();
            for (const r of selected) {
                const tr = body.insertRow();
                tr.append(compactAxis(r));
                for (const [i, [field, , scale]] of fields.entries()) {
                    const td = cell(r, field, scale);
                    if (i < config.axes.length) td.classList.add("axis");
                    tr.append(td);
                }
            }
            wrap.replaceChildren(table);
            wrap.scrollTop = 0;
            if (focus && active) active.focus({preventScroll:true});
            else wrap.scrollLeft = 0;
        }
        draw();
    }
    for (const [id, config] of Object.entries(data.tables)) build(id, config);
})();
