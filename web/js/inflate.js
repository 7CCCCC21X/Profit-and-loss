// 解压: 快照文件里的数据是 gzip 后再 base64 的, 这里用一小段自带的代码解开, 不依赖浏览器的新接口。
(function () {
  'use strict';
  var PB = window.PB = window.PB || {};

  var LENGTH_BASE = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
  var LENGTH_EXTRA = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
  var DIST_BASE = [1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577];
  var DIST_EXTRA = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];
  var CODE_ORDER = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

  // 由每个符号的码长建一张范式哈夫曼表
  function huffman(lengths) {
    var count = new Uint16Array(16), offsets = new Uint16Array(16), symbols = new Uint16Array(lengths.length), i;
    for (i = 0; i < lengths.length; i++) count[lengths[i]]++;
    count[0] = 0;
    for (i = 1; i < 16; i++) offsets[i] = offsets[i - 1] + count[i - 1];
    for (i = 0; i < lengths.length; i++) if (lengths[i]) symbols[offsets[lengths[i]]++] = i;
    return { count: count, symbols: symbols };
  }

  var fixedTables = null;
  function fixed() {
    if (!fixedTables) {
      var lengths = new Uint8Array(288), i;
      for (i = 0; i < 144; i++) lengths[i] = 8;
      for (; i < 256; i++) lengths[i] = 9;
      for (; i < 280; i++) lengths[i] = 7;
      for (; i < 288; i++) lengths[i] = 8;
      var distances = new Uint8Array(30);
      for (i = 0; i < 30; i++) distances[i] = 5;
      fixedTables = { literal: huffman(lengths), distance: huffman(distances) };
    }
    return fixedTables;
  }

  // 解开不带头尾的 DEFLATE 数据
  PB.inflateRaw = function (source, start) {
    var position = start || 0, bitBuffer = 0, bitCount = 0;
    var output = new Uint8Array(Math.max(4096, (source.length - position) * 3)), size = 0;

    function grow(extra) {
      if (size + extra <= output.length) return;
      var bigger = new Uint8Array(Math.max(output.length * 2, size + extra));
      bigger.set(output.subarray(0, size));
      output = bigger;
    }
    function bits(count) {
      while (bitCount < count) {
        if (position >= source.length) throw new Error('压缩数据不完整');
        bitBuffer |= source[position++] << bitCount;
        bitCount += 8;
      }
      var value = bitBuffer & ((1 << count) - 1);
      bitBuffer >>>= count;
      bitCount -= count;
      return value;
    }
    function decode(table) {
      var code = 0, first = 0, index = 0, count = table.count;
      for (var length = 1; length <= 15; length++) {
        if (bitCount === 0) {
          if (position >= source.length) throw new Error('压缩数据不完整');
          bitBuffer = source[position++];
          bitCount = 8;
        }
        code |= bitBuffer & 1;
        bitBuffer >>>= 1;
        bitCount--;
        var n = count[length];
        if (code - n < first) return table.symbols[index + (code - first)];
        index += n;
        first = (first + n) << 1;
        code <<= 1;
      }
      throw new Error('压缩数据已损坏');
    }
    function dynamic() {
      var literals = bits(5) + 257, distances = bits(5) + 1, codes = bits(4) + 4;
      var lengths = new Uint8Array(19), i;
      for (i = 0; i < codes; i++) lengths[CODE_ORDER[i]] = bits(3);
      var codeTable = huffman(lengths);
      var all = new Uint8Array(literals + distances);
      for (i = 0; i < literals + distances;) {
        var symbol = decode(codeTable), repeat = 0, value = 0;
        if (symbol < 16) { all[i++] = symbol; continue; }
        if (symbol === 16) {
          if (i === 0) throw new Error('压缩数据已损坏');
          value = all[i - 1];
          repeat = 3 + bits(2);
        } else if (symbol === 17) repeat = 3 + bits(3);
        else repeat = 11 + bits(7);
        if (i + repeat > literals + distances) throw new Error('压缩数据已损坏');
        while (repeat--) all[i++] = value;
      }
      return { literal: huffman(all.subarray(0, literals)), distance: huffman(all.subarray(literals)) };
    }

    var last = 0;
    while (!last) {
      last = bits(1);
      var type = bits(2);
      if (type === 0) {                      // 原样存放的一段
        bitBuffer = 0;
        bitCount = 0;
        if (position + 4 > source.length) throw new Error('压缩数据不完整');
        var length = source[position] | (source[position + 1] << 8);
        position += 4;
        if (position + length > source.length) throw new Error('压缩数据不完整');
        grow(length);
        output.set(source.subarray(position, position + length), size);
        size += length;
        position += length;
        continue;
      }
      if (type === 3) throw new Error('压缩数据已损坏');
      var tables = type === 1 ? fixed() : dynamic();
      for (;;) {
        var symbol = decode(tables.literal);
        if (symbol < 256) {
          if (size >= output.length) grow(1);
          output[size++] = symbol;
        } else if (symbol === 256) {
          break;
        } else {
          symbol -= 257;
          if (symbol >= 29) throw new Error('压缩数据已损坏');
          var run = LENGTH_BASE[symbol] + bits(LENGTH_EXTRA[symbol]);
          var distanceSymbol = decode(tables.distance);
          if (distanceSymbol >= 30) throw new Error('压缩数据已损坏');
          var distance = DIST_BASE[distanceSymbol] + bits(DIST_EXTRA[distanceSymbol]);
          if (distance > size) throw new Error('压缩数据已损坏');
          grow(run);
          for (var from = size - distance, end = size + run; size < end;) output[size++] = output[from++];
        }
      }
    }
    return output.subarray(0, size);
  };

  // gzip: 跳过文件头再解压(校验和不查: 数据就嵌在同一个文件里)
  PB.gunzip = function (bytes) {
    if (bytes.length < 18 || bytes[0] !== 0x1f || bytes[1] !== 0x8b || bytes[2] !== 8) throw new Error('不是 gzip 数据');
    var flags = bytes[3], position = 10;
    if (flags & 4) position += 2 + (bytes[position] | (bytes[position + 1] << 8));
    if (flags & 8) { while (bytes[position++] !== 0) { /* 文件名 */ } }
    if (flags & 16) { while (bytes[position++] !== 0) { /* 注释 */ } }
    if (flags & 2) position += 2;
    return PB.inflateRaw(bytes, position);
  };

  // base64(gzip(JSON)) -> 对象
  PB.unpack = function (text) {
    var binary = atob(text), bytes = new Uint8Array(binary.length);
    for (var i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
    return JSON.parse(new TextDecoder('utf-8').decode(PB.gunzip(bytes)));
  };
})();
