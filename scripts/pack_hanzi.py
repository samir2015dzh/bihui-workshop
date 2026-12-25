"""把 Make Me a Hanzi 的 graphics.txt 抽成笔画中线的小文件，给造字（26、27 号单）排笔顺、补字用。

用法：python -I scripts/pack_hanzi.py graphics.txt medians.bin
数据许可：graphics.txt 按 Arphic Public License 发布，生成的 medians.bin 也按它发布，要和 ARPHICPL.TXT 放在一起。

格式（小端）：b"BHMD" 版本(u8)=1 字数(u32)，然后按字符排序，每个字：
字符(u16) 笔画数(u8)，每笔：点数(u8) 点(x u8, y u8)…
坐标：原数据 1024 格、y 朝上、900 是顶；这里除以 4，y 改成朝下（0 在顶）。
"""
import json, struct, sys

def main(src, dst):
    out = []
    for line in open(src, encoding="utf-8"):
        line = line.strip()
        if not line:
            continue
        d = json.loads(line)
        ch = d["character"]
        if len(ch) != 1 or ord(ch) > 0xFFFF:
            continue
        strokes = []
        for m in d["medians"]:
            pts = [(min(255, max(0, round(x / 4))), min(255, max(0, round((900 - y) / 4)))) for x, y in m]
            # 去掉重复点
            pts = [p for i, p in enumerate(pts) if i == 0 or p != pts[i - 1]]
            if len(pts) == 1:
                pts = pts * 2
            strokes.append(pts[:255])
        if strokes and len(strokes) < 256:
            out.append((ord(ch), strokes))
    out.sort()
    b = bytearray(b"BHMD") + struct.pack("<BI", 1, len(out))
    for c, strokes in out:
        b += struct.pack("<HB", c, len(strokes))
        for s in strokes:
            b.append(len(s))
            for x, y in s:
                b += bytes((x, y))
    open(dst, "wb").write(b)
    print(len(out), "字", len(b), "字节")

if __name__ == "__main__":
    main(sys.argv[1], sys.argv[2])
