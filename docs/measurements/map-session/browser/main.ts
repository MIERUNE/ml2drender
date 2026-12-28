import { mount } from 'svelte';
import App from './App.svelte';
import EditLab from './EditLab.svelte';
import './style.css';

mount(new URLSearchParams(location.search).has('edits') ? EditLab : App, { target: document.getElementById('app')! });
