interface Bounds {
  west_longitude: number;
  east_longitude: number;
  south_latitude: number;
  north_latitude: number;
}

/** Fields shared by the offline definitions and their areas of use. */
export interface Definition {
  name: `EPSG:${number}`;
  projjson: {
    type: string;
    name: string;
    id: { authority: 'EPSG'; code: number };
    coordinate_system?: { axis: { direction: string }[] };
    bbox?: Bounds;
    usages?: { bbox: Bounds }[];
  };
}
