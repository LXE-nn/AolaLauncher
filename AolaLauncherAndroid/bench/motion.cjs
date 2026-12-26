// Original AVM1 fixture. Generate an uncompressed SWF using only Node built-ins.
const fs = require('node:fs');
const bytes = (...values) => Buffer.from(values);
const join = parts => Buffer.concat(parts);
function u16(n) { const b = Buffer.alloc(2); b.writeUInt16LE(n); return b; }
function u32(n) { const b = Buffer.alloc(4); b.writeUInt32LE(n); return b; }
function rect(width, height) {
    const bits = '10000' + [0, width * 20, 0, height * 20]
        .map(n => n.toString(2).padStart(16, '0')).join('');
    return Buffer.from(bits.padEnd(Math.ceil(bits.length / 8) * 8, '0')
        .match(/.{8}/g).map(s => parseInt(s, 2)));
}
function tag(code, data = Buffer.alloc(0)) {
    const long = data.length >= 63;
    return join([u16((code << 6) | (long ? 63 : data.length)), long ? u32(data.length) : bytes(), data]);
}
function push(value) {
    let data;
    if (typeof value === 'number') data = join([bytes(7), u32(value)]);
    else if (value === null) data = bytes(2);
    else data = join([bytes(0), Buffer.from(value), bytes(0)]);
    return join([bytes(0x96), u16(data.length), data]);
}
function literal(value) {
    if (Array.isArray(value)) return join([...value.slice().reverse().map(literal), push(value.length), bytes(0x42)]);
    if (value && typeof value === 'object') {
        const entries = Object.entries(value);
        return join([...entries.flatMap(([k,v]) => [push(k), literal(v)]), push(entries.length), bytes(0x43)]);
    }
    return push(value);
}
const variable = n => join([push(n), bytes(0x1c)]);
const member = n => join([push(n), bytes(0x4e)]);
function call(object, method, args) {
    return join([...args.slice().reverse().map(literal), push(args.length), object, push(method), bytes(0x52, 0x17)]);
}
const root = variable('_root');
const actor=join([root,member("actor")]);
const tags=[tag(69,u32(0)),tag(9,bytes(28,42,64))];
for(let i=0;i<200;i++){
 const actions=[];
 if(!i)actions.push(call(root,'createEmptyMovieClip',['actor',10]),call(actor,'beginFill',[0x58d8ca,100]),call(actor,'moveTo',[0,220]),call(actor,'lineTo',[120,220]),call(actor,'lineTo',[120,340]),call(actor,'lineTo',[0,340]),call(actor,'endFill',[]));
 actions.push(actor,push('_x'),push(20+Math.min(i,200-i)*5),bytes(0x4f));
 tags.push(tag(12,join([...actions,bytes(0)])),tag(1));
}
const body=join([rect(960,560),u16(25*256),u16(200),...tags,tag(0)]);
fs.writeFileSync(process.argv[2],join([Buffer.from('FWS'),bytes(8),u32(8+body.length),body]));
