import { mount } from 'svelte';
import App from './App.svelte';
import EditLab from './EditLab.svelte';
import Startup from './Startup.svelte';
import './style.css';

const params = new URLSearchParams(location.search);
mount(params.has('startup') ? Startup : params.has('edits') ? EditLab : App, { target: document.getElementById('app')! });
