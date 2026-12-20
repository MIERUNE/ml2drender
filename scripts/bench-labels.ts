// A synthetic grid, not geographic positions. Spread Japanese labels across many
// glyph ranges while keeping every point visible and the placement cost stable.
export const tokyoNames = [
  '東京', '新宿', '渋谷', '品川', '池袋', '上野', '秋葉原', '銀座',
  '丸の内', '浅草', '錦糸町', '両国', '亀戸', '御茶ノ水', '日本橋', '八重洲',
  '中野', '荻窪', '吉祥寺', '三鷹', '高円寺', '国分寺', '立川', '八王子',
  '五反田', '大崎', '田町', '浜松町', '有楽町', '恵比寿', '目黒', '代々木',
  '下北沢', '三軒茶屋', '二子玉川', '自由が丘', '駒沢大学', '明大前', '調布', '府中',
  '赤羽', '王子', '駒込', '巣鴨', '日暮里', '田端', '北千住', '綾瀬',
  '六本木', '赤坂', '虎ノ門', '青山', '表参道', '飯田橋', '九段下', '神保町',
  '豊洲', 'お台場', '勝どき', '月島', '築地', '新橋', 'ひばりヶ丘', '汐留',
];
export const tokyoView = {center: [139.7671, 35.6812] as [number, number], zoom: 14, width: 1024, height: 768};

// `center` moved by (dx, dy) CSS px at `zoom`.
export function shift([lng, lat]: [number, number], zoom: number, dx: number, dy: number): [number, number] {
  const size = 512 * 2 ** zoom;
  const x = (lng + 180) / 360 * size + dx;
  const y = (1 - Math.log(Math.tan(Math.PI / 4 + lat * Math.PI / 360)) / Math.PI) / 2 * size + dy;
  return [x / size * 360 - 180, Math.atan(Math.sinh(Math.PI * (1 - 2 * y / size))) * 180 / Math.PI];
}
