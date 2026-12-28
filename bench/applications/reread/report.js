(() => {
  "use strict";
  const form = document.getElementById("filters");
  const rows = Array.from(document.querySelectorAll("#matrix tbody tr"));
  const fields = Array.from(form.querySelectorAll("select"));
  const count = document.getElementById("count");
  function selectRows() {
    let n = 0;
    for (const row of rows) {
      row.hidden = !fields.every(field => !field.value || row.dataset[field.name] === field.value);
      if (!row.hidden) n++;
    }
    count.textContent = n ? n + " 件を表示 ／ 全 " + rows.length + " 件" : "該当する条件はありません";
  }
  form.addEventListener("change", selectRows);
  form.addEventListener("submit", event => event.preventDefault());
  document.getElementById("clear").addEventListener("click", () => {
    fields.forEach(field => field.value = "");
    selectRows();
  });
  for (const button of document.querySelectorAll("[data-show]")) {
    button.addEventListener("click", () => {
      fields.forEach(field => field.value = "");
      form.elements.namedItem("comparison").value = button.dataset.show;
      form.elements.namedItem("decision").value = button.dataset.state || "";
      selectRows();
      document.getElementById("conditions").scrollIntoView();
      fields[0].focus({preventScroll: true});
    });
  }
  form.hidden = false;
  document.querySelectorAll(".interactive").forEach(el => el.hidden = false);
  selectRows();

  const words = document.getElementById("words");
  function recalc() {
    const m = Number(words.value), n = 3 * m;
    let extensions = 0;
    for (let end = 5; end < m; end *= 2) extensions += 3 * end;
    const values = {
      initial: n * (n - 1) / 2,
      repeated: n * n,
      prefix: extensions,
      deferred: extensions + (m === 1 ? 3 : 6),
      scans: n * (n + 1) / 2,
      hits: n,
      pending: 2 * m * (m - 1),
      descending: m * (m - 1),
      links: 3 * m * (m + 1) / 2,
      writes: m,
    };
    for (const [key, value] of Object.entries(values)) {
      document.querySelectorAll('[data-cost="' + key + '"]').forEach(node => {
        node.textContent = value.toLocaleString("ja-JP");
      });
    }
    document.getElementById("words-label").textContent = "格子 " + m + " 語";
    document.getElementById("passes").textContent = "1周の共有読取は " + n + " 語";
  }
  words.addEventListener("input", recalc);
  recalc();
})();
