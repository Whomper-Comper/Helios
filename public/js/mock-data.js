// Phase 1 (UI Only) — Mocked preview data. No real Elo formulas or live API calls yet.
window.HVN_MOCK_DATA = {
  players: [
    { id: 'p1', rank: 1, name: 'Valkyrie', nation: 'Aurelia', tier: 'S', rating: 2145, delta: 24, wins: 82, losses: 19, winRate: 81.2, streak: 'W6', region: 'EU' },
    { id: 'p2', rank: 2, name: 'Kestrel', nation: 'Nordmark', tier: 'S', rating: 2098, delta: 12, wins: 74, losses: 22, winRate: 77.1, streak: 'W3', region: 'NA' },
    { id: 'p3', rank: 3, name: 'Ironclad', nation: 'Valoria', tier: 'S', rating: 2064, delta: -8, wins: 69, losses: 25, winRate: 73.4, streak: 'L1', region: 'EU' },
    { id: 'p4', rank: 4, name: 'Solstice', nation: 'Solara', tier: 'A', rating: 1982, delta: 19, wins: 61, losses: 28, winRate: 68.5, streak: 'W4', region: 'SA' },
    { id: 'p5', rank: 5, name: 'Nyx', nation: 'Aurelia', tier: 'A', rating: 1940, delta: -14, wins: 58, losses: 31, winRate: 65.2, streak: 'L2', region: 'NA' },
    { id: 'p6', rank: 6, name: 'Boreal', nation: 'Nordmark', tier: 'A', rating: 1905, delta: 7, wins: 53, losses: 30, winRate: 63.9, streak: 'W2', region: 'EU' },
    { id: 'p7', rank: 7, name: 'Cinder', nation: 'Kharad', tier: 'A', rating: 1876, delta: 0, wins: 49, losses: 32, winRate: 60.5, streak: 'W1', region: 'AP' },
    { id: 'p8', rank: 8, name: 'Mirage', nation: 'Solara', tier: 'B', rating: 1812, delta: 15, wins: 44, losses: 35, winRate: 55.7, streak: 'W2', region: 'NA' },
    { id: 'p9', rank: 9, name: 'Tactician', nation: 'Valoria', tier: 'B', rating: 1785, delta: -11, wins: 41, losses: 38, winRate: 51.9, streak: 'L1', region: 'EU' },
    { id: 'p10', rank: 10, name: 'Driftwood', nation: 'Kharad', tier: 'B', rating: 1742, delta: 5, wins: 37, losses: 39, winRate: 48.7, streak: 'W1', region: 'SA' }
  ],
  nations: [
    { id: 'n1', rank: 1, name: 'Aurelia', tag: 'AUR', avgRating: 1994, delta: 18, activePlayers: 48, wins: 312, losses: 141, winRate: 68.9 },
    { id: 'n2', rank: 2, name: 'Nordmark', tag: 'NRM', avgRating: 1951, delta: 9, activePlayers: 42, wins: 280, losses: 156, winRate: 64.2 },
    { id: 'n3', rank: 3, name: 'Valoria', tag: 'VAL', avgRating: 1908, delta: -6, activePlayers: 51, wins: 295, losses: 188, winRate: 61.1 },
    { id: 'n4', rank: 4, name: 'Solara', tag: 'SOL', avgRating: 1865, delta: 14, activePlayers: 36, wins: 214, losses: 158, winRate: 57.5 },
    { id: 'n5', rank: 5, name: 'Kharad', tag: 'KHR', avgRating: 1810, delta: -12, activePlayers: 33, wins: 179, losses: 172, winRate: 51.0 }
  ],
  matches: [
    { id: 'm104', map: 'World Classic', mode: 'HvN 16p', winner: 'Valkyrie (Aurelia)', runnerUp: 'Kestrel (Nordmark)', duration: '18m 42s', ratingSwing: '+24 / -16', ended: '12m ago' },
    { id: 'm103', map: 'Europe High-Res', mode: 'HvN 24p', winner: 'Solstice (Solara)', runnerUp: 'Ironclad (Valoria)', duration: '24m 15s', ratingSwing: '+19 / -8', ended: '41m ago' },
    { id: 'm102', map: 'Archipelago', mode: 'HvN 12p', winner: 'Kestrel (Nordmark)', runnerUp: 'Nyx (Aurelia)', duration: '15m 09s', ratingSwing: '+12 / -14', ended: '1h ago' },
    { id: 'm101', map: 'Pangaea', mode: 'HvN 32p', winner: 'Boreal (Nordmark)', runnerUp: 'Tactician (Valoria)', duration: '31m 50s', ratingSwing: '+7 / -11', ended: '2h ago' },
    { id: 'm100', map: 'World Classic', mode: 'HvN 16p', winner: 'Mirage (Solara)', runnerUp: 'Driftwood (Kharad)', duration: '20m 04s', ratingSwing: '+15 / -9', ended: '3h ago' }
  ]
};
