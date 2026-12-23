// Several combos at once.
RO.on(".combo-bulk", (bar) => {
  const { $, $$, t } = RO;
  const boxes = () => $$("[data-combo]").filter((c) => !c.hidden).map((c) => $("[data-select]", c));
  const all = $("[data-select-all]", bar), count = $("[data-count]", bar);
  const sync = () => {
    const list = boxes(), chosen = $$("[data-select]:checked");
    all.checked = list.length > 0 && chosen.length === list.length;
    all.indeterminate = chosen.length > 0 && !all.checked;
    count.textContent = chosen.length ? `${chosen.length} ${t("selected")}` : `${t("Select all")} (${list.length})`;
    $("[data-chosen]", bar).hidden = !chosen.length;
    $("[data-names]", bar).value = chosen.map((b) => b.value).join("\n");
    $("[data-ids]", bar).value = chosen.map((b) => b.dataset.id).join("\n");
  };
  all.addEventListener("change", () => { for (const box of boxes()) box.checked = all.checked; sync(); });
  for (const box of $$("[data-select]")) box.addEventListener("change", sync);
  $("[data-filter='[data-combo]']")?.addEventListener("input", () => setTimeout(sync));
});
