// Installer functions use a closing brace at the start of a line.
function extract(source: string, signature: string, name: string) {
  const body = source.match(new RegExp(`^${signature} \\{[\\s\\S]*?^\\}`, "m"))?.[0];
  if (!body) throw new Error(`Missing installer function: ${name}`);
  return body;
}

export function shellFunctions(source: string, ...names: string[]) {
  return names.map((name) => extract(source, `${name}\\(\\)`, name)).join("\n");
}

export function powershellFunctions(source: string, ...names: string[]) {
  return names.map((name) => extract(source, `function ${name}(?:\\([^\\n]*\\))?`, name)).join("\n");
}
