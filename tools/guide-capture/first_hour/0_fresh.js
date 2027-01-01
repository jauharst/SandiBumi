// First hour: a fresh project named SANDI-Field and a first-launch workspace, then reload.
// The window writes its workspace back as it unloads, so writing is switched off before the
// two remembered entries are removed; otherwise the empty project opens on the last project's
// panes and well name.
const info = await inv('new_project', { path: SANDBOX + 'first\\SANDI-Field.duckdb' });
Storage.prototype.setItem = function () {};
localStorage.removeItem('sandibumi.autosave');
localStorage.removeItem('sandibumi.workspace');
setTimeout(() => location.reload(), 300);
return info.name;
