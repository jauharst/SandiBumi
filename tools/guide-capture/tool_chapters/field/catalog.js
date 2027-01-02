// tool_inspector on the field wells: the Curve Catalog tab. Run after open.js has opened the Inspector.
const root = paneOf('Inspector');
const t = [...root.querySelectorAll('button, [role=tab]')].find((e) => e.textContent.trim() === 'Curve Catalog'); if (t) t.click();
await sleep(5000);
return { tabs: [...root.querySelectorAll('button, [role=tab]')].map((e) => e.textContent.trim()).filter((x) => x && x.length < 24).slice(0, 14), inputs: [...root.querySelectorAll('input')].map((i) => i.placeholder).slice(0, 6), head: [...root.querySelectorAll('th')].map((h) => h.textContent.trim()).slice(0, 14), rows: [...root.querySelectorAll('tbody tr')].length, first: [...root.querySelectorAll('tbody tr')].slice(0, 6).map((r) => r.innerText.replace(/\s+/g, ' ').slice(0, 150)), text: root.innerText.replace(/\s+/g, ' ').slice(0, 300) };
