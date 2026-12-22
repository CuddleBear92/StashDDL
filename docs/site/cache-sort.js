const table = document.querySelector("#cache-stats");
if (table) {
  const headers = Array.from(table.tHead.rows[0].cells);
  const body = table.querySelector("#cache-sites");
  headers[0].setAttribute("aria-sort", "ascending");
  headers.forEach((header, column) => {
    const button = document.createElement("button");
    button.type = "button";
    button.textContent = header.textContent;
    header.replaceChildren(button);
    button.addEventListener("click", () => {
      const direction = header.getAttribute("aria-sort") === "ascending" ||
        (header.getAttribute("aria-sort") === null && column !== 0) ? -1 : 1;
      const rows = Array.from(body.rows);
      rows.sort((a, b) => {
        const av = a.cells[column].dataset.sort;
        const bv = b.cells[column].dataset.sort;
        const nameOrder = a.cells[0].dataset.sort.localeCompare(b.cells[0].dataset.sort, "en");
        if (av === "" || bv === "") return (av === "") - (bv === "") || nameOrder;
        return direction * (column === 0 ? nameOrder : Number(av) - Number(bv)) || nameOrder;
      });
      body.append(...rows);
      headers.forEach((th) => th.removeAttribute("aria-sort"));
      header.setAttribute("aria-sort", direction === 1 ? "ascending" : "descending");
    });
  });
}
