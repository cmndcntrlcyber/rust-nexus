/**
 * nexus-mesh-viz — Three.js InstancedMesh topology visualizer.
 *
 * Renders a P2P node graph with:
 *  - InstancedMesh for nodes (shared SphereGeometry, batched matrix updates)
 *  - InstancedMesh for edges (CylinderGeometry instances positioned between peers)
 *  - Frustum culling (Three.js default on InstancedMesh)
 *  - LOD-aware geometry swap at camera distance thresholds
 *  - Orbit controls for navigation
 *
 * Designed for 100+ node topologies.
 */

import * as THREE from "three";
import { OrbitControls } from "three/addons/controls/OrbitControls.js";

// ── Configuration ───────────────────────────────────────────────

const NODE_RADIUS = 0.3;
const EDGE_RADIUS = 0.04;
const MAX_NODES = 512;
const MAX_EDGES = 2048;
const SPREAD = 40;

const COLOR_NODE_DEFAULT = new THREE.Color(0x5eead4);
const COLOR_NODE_STALE = new THREE.Color(0xf87171);
const COLOR_EDGE = new THREE.Color(0x1f2940);

// ── Scene setup ─────────────────────────────────────────────────

const renderer = new THREE.WebGLRenderer({ antialias: true });
renderer.setPixelRatio(Math.min(window.devicePixelRatio, 2));
renderer.setSize(window.innerWidth, window.innerHeight);
renderer.setClearColor(0x0b1020);
document.body.appendChild(renderer.domElement);

const scene = new THREE.Scene();
scene.fog = new THREE.FogExp2(0x0b1020, 0.012);

const camera = new THREE.PerspectiveCamera(
  60,
  window.innerWidth / window.innerHeight,
  0.1,
  200
);
camera.position.set(0, 20, 40);

const controls = new OrbitControls(camera, renderer.domElement);
controls.enableDamping = true;
controls.dampingFactor = 0.08;
controls.minDistance = 5;
controls.maxDistance = 120;

// Ambient + directional light
scene.add(new THREE.AmbientLight(0x404060, 1.0));
const dirLight = new THREE.DirectionalLight(0xffffff, 0.6);
dirLight.position.set(20, 30, 10);
scene.add(dirLight);

// ── Node InstancedMesh ──────────────────────────────────────────

const nodeGeoHi = new THREE.SphereGeometry(NODE_RADIUS, 16, 12);
const nodeGeoLo = new THREE.SphereGeometry(NODE_RADIUS, 6, 4);
const nodeMat = new THREE.MeshStandardMaterial({
  color: 0xffffff,
  metalness: 0.3,
  roughness: 0.6,
});

const nodesMeshHi = new THREE.InstancedMesh(nodeGeoHi, nodeMat, MAX_NODES);
const nodesMeshLo = new THREE.InstancedMesh(nodeGeoLo, nodeMat, MAX_NODES);
nodesMeshHi.instanceMatrix.setUsage(THREE.DynamicDrawUsage);
nodesMeshLo.instanceMatrix.setUsage(THREE.DynamicDrawUsage);
nodesMeshHi.count = 0;
nodesMeshLo.count = 0;
// Three.js applies frustum culling to InstancedMesh by default.

scene.add(nodesMeshHi);
scene.add(nodesMeshLo);

// Per-instance color attribute
const nodeColors = new Float32Array(MAX_NODES * 3);
nodesMeshHi.instanceColor = new THREE.InstancedBufferAttribute(nodeColors, 3);
nodesMeshLo.instanceColor = nodesMeshHi.instanceColor;

// ── Edge InstancedMesh ──────────────────────────────────────────

const edgeGeo = new THREE.CylinderGeometry(EDGE_RADIUS, EDGE_RADIUS, 1, 4, 1);
edgeGeo.translate(0, 0.5, 0);
edgeGeo.rotateX(Math.PI / 2);
const edgeMat = new THREE.MeshBasicMaterial({
  color: COLOR_EDGE,
  transparent: true,
  opacity: 0.5,
});
const edgesMesh = new THREE.InstancedMesh(edgeGeo, edgeMat, MAX_EDGES);
edgesMesh.instanceMatrix.setUsage(THREE.DynamicDrawUsage);
edgesMesh.count = 0;
scene.add(edgesMesh);

// ── State ───────────────────────────────────────────────────────

/** @type {{ id: string, pos: THREE.Vector3, stale: boolean }[]} */
const nodes = [];
/** @type {{ from: number, to: number }[]} */
const edges = [];

const _mat = new THREE.Matrix4();
const _pos = new THREE.Vector3();
const _scale = new THREE.Vector3(1, 1, 1);
const _quat = new THREE.Quaternion();
const _dir = new THREE.Vector3();

// ── Public API ──────────────────────────────────────────────────

/**
 * Add or update a node. Call once per heartbeat.
 * @param {string} id  - Peer ID (hex).
 * @param {number} x
 * @param {number} y
 * @param {number} z
 * @param {boolean} [stale=false]
 */
export function upsertNode(id, x, y, z, stale = false) {
  let idx = nodes.findIndex((n) => n.id === id);
  if (idx === -1) {
    if (nodes.length >= MAX_NODES) return;
    idx = nodes.length;
    nodes.push({ id, pos: new THREE.Vector3(x, y, z), stale });
  } else {
    nodes[idx].pos.set(x, y, z);
    nodes[idx].stale = stale;
  }
  applyNodeTransform(idx);
}

/**
 * Set the edge list (full replacement each tick).
 * @param {{ from: number, to: number }[]} newEdges
 */
export function setEdges(newEdges) {
  edges.length = 0;
  edges.push(...newEdges.slice(0, MAX_EDGES));
  rebuildEdges();
}

// ── Internal ────────────────────────────────────────────────────

function applyNodeTransform(idx) {
  const n = nodes[idx];
  _mat.compose(n.pos, _quat, _scale);
  nodesMeshHi.setMatrixAt(idx, _mat);
  nodesMeshLo.setMatrixAt(idx, _mat);

  const col = n.stale ? COLOR_NODE_STALE : COLOR_NODE_DEFAULT;
  nodesMeshHi.setColorAt(idx, col);

  nodesMeshHi.count = nodes.length;
  nodesMeshLo.count = nodes.length;
  nodesMeshHi.instanceMatrix.needsUpdate = true;
  nodesMeshLo.instanceMatrix.needsUpdate = true;
  nodesMeshHi.instanceColor.needsUpdate = true;
}

function rebuildEdges() {
  for (let i = 0; i < edges.length; i++) {
    const { from, to } = edges[i];
    if (from >= nodes.length || to >= nodes.length) continue;
    const a = nodes[from].pos;
    const b = nodes[to].pos;
    _dir.subVectors(b, a);
    const len = _dir.length();
    _dir.normalize();
    const mid = _pos.addVectors(a, b).multiplyScalar(0.5);
    _mat.identity();
    _mat.lookAt(a, b, THREE.Object3D.DEFAULT_UP);
    _mat.setPosition(a);
    _mat.scale(new THREE.Vector3(1, 1, len));
    edgesMesh.setMatrixAt(i, _mat);
  }
  edgesMesh.count = edges.length;
  edgesMesh.instanceMatrix.needsUpdate = true;
}

// ── LOD switching ───────────────────────────────────────────────

const LOD_DISTANCE = 50;

function updateLOD() {
  const dist = camera.position.length();
  nodesMeshHi.visible = dist < LOD_DISTANCE;
  nodesMeshLo.visible = dist >= LOD_DISTANCE;
}

// ── Demo data ───────────────────────────────────────────────────

function seedDemoTopology(count) {
  for (let i = 0; i < count; i++) {
    const theta = Math.random() * Math.PI * 2;
    const phi = Math.acos(2 * Math.random() - 1);
    const r = SPREAD * Math.cbrt(Math.random());
    const x = r * Math.sin(phi) * Math.cos(theta);
    const y = r * Math.sin(phi) * Math.sin(theta);
    const z = r * Math.cos(phi);
    upsertNode(`demo-${i.toString(16).padStart(4, "0")}`, x, y, z, Math.random() < 0.1);
  }
  // Random edges (each node connects to 1–3 neighbors)
  const demoEdges = [];
  for (let i = 0; i < count; i++) {
    const peerCount = 1 + Math.floor(Math.random() * 3);
    for (let j = 0; j < peerCount; j++) {
      const to = Math.floor(Math.random() * count);
      if (to !== i) demoEdges.push({ from: i, to });
    }
  }
  setEdges(demoEdges);
}

seedDemoTopology(150);
document.getElementById("node-count").textContent = nodes.length.toString();

// ── Render loop ─────────────────────────────────────────────────

let frameCount = 0;
let lastFpsTime = performance.now();
const fpsEl = document.getElementById("fps");

function animate() {
  requestAnimationFrame(animate);
  controls.update();
  updateLOD();
  renderer.render(scene, camera);

  frameCount++;
  const now = performance.now();
  if (now - lastFpsTime >= 1000) {
    fpsEl.textContent = frameCount.toString();
    frameCount = 0;
    lastFpsTime = now;
  }
}

animate();

window.addEventListener("resize", () => {
  camera.aspect = window.innerWidth / window.innerHeight;
  camera.updateProjectionMatrix();
  renderer.setSize(window.innerWidth, window.innerHeight);
});
