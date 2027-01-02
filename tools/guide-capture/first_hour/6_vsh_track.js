// First hour, picture 8: the computed VSH on the log at 1:500. The layout is the built-in
// Standard one with a VSH track added (the chapter adds it through Plot, Properties and keeps
// it with Save Layout).
const std = (await inv('list_layouts')).find((l) => l.name === 'Standard Layout');
const lay = JSON.parse(JSON.stringify(std));
lay.name = 'Standard with VSH';
const vsh = JSON.parse(JSON.stringify(std.tracks[0]));
vsh.title = 'VSH';
vsh.curves = [{ ...vsh.curves[0], curve_name: 'VSH', color: '#8a6a62', min: 0, max: 1, fill_color: '#8a6a62' }];
lay.tracks.push(vsh);
await inv('save_document', { docType: 'layout', name: lay.name, json: JSON.stringify(lay) });
setTimeout(() => location.reload(), 300);
return lay.tracks.map((t) => t.title + ':' + t.curves.map((c) => c.curve_name).join('+'));
