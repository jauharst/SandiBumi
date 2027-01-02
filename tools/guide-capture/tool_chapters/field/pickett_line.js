// tool_pickett, second step: type the slope M and the product ARW into the pane pickett.js left open.
const root = paneOf('Pickett');
const ins = [...root.querySelectorAll('input')].filter((i) => i.placeholder === 'pick');
const type = (el, v) => { Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(el, String(v)); el.dispatchEvent(new Event('input', { bubbles: true })); el.dispatchEvent(new Event('change', { bubbles: true })); el.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })); };
type(ins[0], M); await sleep(500); type(ins[1], ARW); await sleep(1500);
return { n: ins.length, rows: root.innerText.replace(/\s+/g, ' ').slice(-120), status: status() };
