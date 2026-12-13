// From the repo root: npm install --prefix target/logo-tools @resvg/resvg-js@2.6.2
// Then run: node assets/render-icons.cjs
const { Resvg } = require('../target/logo-tools/node_modules/@resvg/resvg-js');
const fs = require('node:fs');
const svg = fs.readFileSync(__dirname + '/beamsen.svg');
const small = fs.readFileSync(__dirname + '/beamsen-small.svg');
const sizes = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256];
const directory = Buffer.alloc(6 + 16 * sizes.length);
directory.writeUInt16LE(1, 2);
directory.writeUInt16LE(sizes.length, 4);
let offset = directory.length;
const images = sizes.map((size, i) => {
  const png = new Resvg(size <= 32 ? small : svg, { fitTo: { mode: 'width', value: size } }).render().asPng();
  const entry = 6 + i * 16;
  directory[entry] = directory[entry + 1] = size % 256;
  directory.writeUInt16LE(1, entry + 4);
  directory.writeUInt16LE(32, entry + 6);
  directory.writeUInt32LE(png.length, entry + 8);
  directory.writeUInt32LE(offset, entry + 12);
  offset += png.length;
  if (size === 256) fs.writeFileSync(__dirname + '/beamsen.png', png);
  if (size === 32) fs.writeFileSync(__dirname + '/beamsen-small.png', png);
  return png;
});
fs.writeFileSync(__dirname + '/beamsen.ico', Buffer.concat([directory, ...images]));
