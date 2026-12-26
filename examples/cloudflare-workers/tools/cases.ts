export const cases = ['off', 'on'].flatMap(cache => [0, 1].flatMap(overlap =>
  ['range','batch'].map(glyphs => 'cache=' + cache + '&overlap=' + overlap + '&glyphs=' + glyphs)));
