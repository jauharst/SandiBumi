// tool_crossplot, second step: press Apply in the Properties dialog xplot.js left open.
byText('.modal-dialog button', 'Apply').click();
await sleep(2500);
const root = paneOf('Crossplot');
return { status: status(), text: root.innerText.replace(/\s+/g, ' ').slice(0, 500) };
